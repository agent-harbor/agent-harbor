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

The m1-mini host mode (`--host-mode m1-mini`; the operator's answer to Q15,
decided 2026-11-16 by Zahary Karadjov): runs at load 47.9 with warning memory
pressure count there, as everyday-use figures, while the default m4 mode
still rejects the same runs (in the bench and in the checker); a run without
its load or memory pressure, or recorded on another host, is refused; the
host mode the export records must be the checker's; the export must carry
EverydayThreshold exactly, the everyday note and label, and each run's load
and memory pressure in its markdown row; and the bench's own wait refuses
--any-load in that mode, starts at once on a loaded m1-mini and stops on
critical memory pressure.

The m1-mini load limit (`--max-load`; the operator's decision of 2026-11-17
by Zahary Karadjov, "load at most 16" for the Grok rerun): the bench waits
while m1-mini's load is above it, rejects a run recorded above it, and the
export records it; the checker re-applies it, refuses it on an m4 export and
refuses a non-positive one; the CLI refuses it outside m1-mini mode.
`--chrome` reaches the driver's command line, and compact() keeps the
browser binary, posture and window each run had. A first audible reply at or
before the end of speech is rejected, and bench() judges a saved run again
under the current rules before it skips that run's case (the driver is then
replaced by a recorded run: a real one launches a browser).

Doubles, and why each is justified: the runs are synthetic records in the
shape browser_bench.compact() makes from the driver's report (a real run is
a Chromium launch per utterance, and a test cannot choose its load or make
it fail in a chosen way); the export, its summary and its markdown are the
real build_export(), summarize() and markdown(). The README is a file under
tmp_path, so a test can drop the link. The bench's wait reads the host's
load through guard.host_load, which the wait tests replace with a recorded
snapshot (a test cannot choose this host's load or memory pressure, and must
not wait the 15 s poll). The real export against the local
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
# m1-mini under its everyday load, as the 2026-11-15 Grok runs recorded it.
M1 = {"host": "m1-mini", "at": T0, "loadavg": [47.9, 34.68, 27.69], "ncpu": 10, "memory_pressure": "warning",
      "memory_free_pct": 37, "swap_used_mb": 6657.4}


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
           any_load=False, host_mode="m4", check_mode=None, max_load=None):
    runs = [run(service, u, k, load, any_load=any_load) for u in bb.UTTERANCES for k in (1, 2, 3)]
    doc = bb.build_export(service, STAMP, 3, runs, created="2026-11-03T14:00:00+0200", any_load=any_load,
                          host_mode=host_mode, max_load=max_load)
    if mutate:
        mutate(doc)
    stem = tmp_path / "results" / f"2026-11-03-m4-browser-{service}"
    stem.parent.mkdir(parents=True, exist_ok=True)
    stem.with_suffix(".json").write_text(json.dumps(doc, indent=1))
    md = bb.markdown(doc)
    stem.with_suffix(".md").write_text(mutate_md(md) if mutate_md else md)
    rd = tmp_path / "README.md"
    rd.write_text(f"see [x](results/{stem.name}.md)\n" if readme else "nothing\n")
    return check.check(stem.with_suffix(".json"), rd, host_mode=check_mode or host_mode)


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
                     "posture": "end-user", "window": "offscreen",
                     "browser": "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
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
    assert (c["evidence"]["posture"], c["evidence"]["window"]) == ("end-user", "offscreen")
    assert c["evidence"]["browser"].endswith("/Google Chrome")


# --------------------------------------------------------------------------
# m1-mini host mode (Q15, decided 2026-11-16 by Zahary Karadjov)
# --------------------------------------------------------------------------

EVERYDAY = bb.guard.EverydayThreshold()


def m1_export(tmp_path, **kw):
    return export(tmp_path, service="grok", load=M1, host_mode="m1-mini", **kw)


def test_m1_mini_mode_accepts_loaded_runs(tmp_path):
    loaded = run("grok", "question", 1, load=M1)
    assert bb.run_reasons(EVERYDAY, "measurement", loaded) == []
    # Critical memory pressure stops the bench, but a run that recorded it still counts.
    assert bb.run_reasons(EVERYDAY, "measurement", run("grok", "long", 2, load=dict(M1, memory_pressure="critical"))) == []
    assert m1_export(tmp_path) == []
    doc = json.loads((tmp_path / "results" / "2026-11-03-m4-browser-grok.json").read_text())
    assert (doc["kind"], doc["host_mode"], doc["host"]) == ("measurement", "m1-mini", "m1-mini")
    assert doc["threshold"] == EVERYDAY.as_dict() and doc["note"] == bb.EVERYDAY_NOTE
    assert len(doc["runs"]) == 9 and doc["summary"]["load_1min"] == [47.9, 47.9]
    md = (tmp_path / "results" / "2026-11-03-m4-browser-grok.md").read_text()
    assert bb.guard.EVERYDAY_LABEL in md and "--host-mode m1-mini" in md
    assert f"| {STAMP}-grok-long-r3 | " in md and "| 47.90 | 47.90 | warning / warning |" in md


def test_the_default_mode_still_rejects_loaded_runs(tmp_path):
    idle = bb.guard.IdleThreshold()
    reasons = bb.run_reasons(idle, "measurement", run("grok", "question", 1, load=M1))
    assert "conductor host load before 47.90 > 2.50" in reasons
    assert "conductor host memory pressure after warning" in reasons
    # The bench in m4 mode, given the same runs, accepts none of them.
    problems = export(tmp_path, service="grok", load=M1)
    assert any("smalltalk repeat 1: 0 accepted runs" in p for p in problems)
    # The m1-mini export checked in the default mode fails its mode, its
    # threshold, its note-free kind and the idle threshold of every run.
    problems = m1_export(tmp_path, check_mode="m4")
    assert "the export is an m1-mini export, checked with --host-mode m4" in problems
    assert "the idle threshold is not guard.IdleThreshold's" in problems
    assert any("conductor host load before 47.90 > 2.50" in p for p in problems)
    # Relabelled as an m4 export with the idle threshold, the loaded runs still fail.
    problems = m1_export(tmp_path, check_mode="m4", mutate=lambda d: d.update(
        host_mode="m4", threshold=bb.guard.IdleThreshold().as_dict()))
    assert problems and all("> 2.50" in p or "memory pressure" in p for p in problems), problems


@pytest.mark.parametrize("mutation, expected", [
    (lambda r: r.pop("load_before"), "conductor host load before: not recorded"),
    (lambda r: r.update(load_after={}), "conductor host load after: not recorded"),
    (lambda r: r["load_before"].update(loadavg=[]), "conductor host load before: not recorded"),
    (lambda r: r["load_after"].pop("memory_pressure"), "conductor host memory pressure after not recorded"),
    (lambda r: r["load_before"].update(memory_pressure="unknown"), "memory pressure before not recorded (unknown)"),
    (lambda r: r["load_before"].update(host="m4"), "conductor host before is 'm4', not m1-mini"),
])
def test_m1_mini_mode_refuses_a_run_without_its_load_records(tmp_path, mutation, expected):
    r = run("grok", "smalltalk", 1, load=M1)
    mutation(r)
    assert any(expected in x for x in bb.run_reasons(EVERYDAY, "measurement", r))
    # The bench's export leaves such a run out (judged again), so the case has no accepted run ...
    runs = [run("grok", u, k, M1) for u in bb.UTTERANCES for k in (1, 2, 3)]
    mutation(runs[0])
    doc = bb.build_export("grok", STAMP, 3, runs, host_mode="m1-mini")
    assert len(doc["runs"]) == 8 and any(expected in x for x in doc["rejected"][0]["rejected"])
    # ... and a run smuggled into the export's accepted runs fails the checker.
    problems = m1_export(tmp_path, mutate=first_run(mutation))
    assert any(expected in p for p in problems), problems


def test_the_export_mode_must_match_the_checker_mode(tmp_path):
    # An m4 export checked as m1-mini: its mode and threshold are not m1-mini's.
    problems = export(tmp_path, service="grok", check_mode="m1-mini")
    assert "the export is an m4 export, checked with --host-mode m1-mini" in problems
    assert "the threshold is not guard.EverydayThreshold's (--host-mode m1-mini)" in problems
    # An export that records no host mode is an m4 one.
    problems = m1_export(tmp_path, mutate=lambda d: d.pop("host_mode"))
    assert "the export is an m4 export, checked with --host-mode m1-mini" in problems
    # The recorded mode alone, or the threshold alone, changed: each fails.
    assert "the export is an m4 export, checked with --host-mode m1-mini" in m1_export(
        tmp_path, mutate=lambda d: d.update(host_mode="m4"))
    problems = m1_export(tmp_path, mutate=lambda d: d.update(threshold=bb.guard.IdleThreshold().as_dict()))
    assert "the threshold is not guard.EverydayThreshold's (--host-mode m1-mini)" in problems
    # Not the superseded 2026-11-04 rule either: the browser bench never ran under it.
    problems = m1_export(tmp_path, mutate=lambda d: d.update(
        threshold=bb.guard.EverydayThreshold(server_load_fraction=1.0).as_dict()))
    assert "the threshold is not guard.EverydayThreshold's (--host-mode m1-mini)" in problems


@pytest.mark.parametrize("mutation, mutate_md, expected", [
    (lambda d: d.update(note=bb.NOTES["measurement"]), None, "must say it was judged by guard.EverydayThreshold"),
    (lambda d: d.update(kind="diagnostic", note=bb.NOTES["diagnostic"]), None, "kind 'diagnostic'"),
    (None, lambda md: md.replace(bb.guard.EVERYDAY_LABEL, "Figures."), "everyday-use figures (guard.EVERYDAY_LABEL)"),
    (None, lambda md: md.replace("warning / warning", "normal / normal", 1),
     "its markdown row does not show its load and memory pressure"),
    (None, lambda md: md.replace("| 47.90 | 47.90 |", "| 4.79 | 47.90 |", 1),
     "its markdown row does not show its load and memory pressure"),
])
def test_an_m1_mini_export_says_what_it_is(tmp_path, mutation, mutate_md, expected):
    problems = m1_export(tmp_path, mutate=mutation, mutate_md=mutate_md)
    assert any(expected in p for p in problems), problems


def test_the_label_survives_rewrapped_prose(tmp_path):
    words = bb.guard.EVERYDAY_LABEL.split()
    wrapped = " ".join(words[:8]) + "\n" + " ".join(words[8:])
    assert m1_export(tmp_path, mutate_md=lambda md: md.replace(bb.guard.EVERYDAY_LABEL, wrapped)) == []


def test_summarize_judges_saved_runs_under_the_export_mode():
    # Runs a diagnostic bench saved on m1-mini count in an m1-mini export ...
    diag = [run("grok", u, k, M1, any_load=True) for u in bb.UTTERANCES for k in (1, 2, 3)]
    assert all(r["accepted"] for r in diag)
    doc = bb.build_export("grok", STAMP, 3, diag, host_mode="m1-mini")
    assert len(doc["runs"]) == 9 and doc["rejected"] == [] and doc["host"] == "m1-mini"
    # ... the same runs in a default-mode measurement export do not ...
    assert bb.build_export("grok", STAMP, 3, diag)["runs"] == []
    # ... and runs an m4 bench accepted do not count as m1-mini's.
    m4_runs = [run("grok", u, k, IDLE) for u in bb.UTTERANCES for k in (1, 2, 3)]
    doc = bb.build_export("grok", STAMP, 3, m4_runs, host_mode="m1-mini")
    assert doc["runs"] == [] and all(any("not m1-mini" in x for x in r["rejected"]) for r in doc["rejected"])
    # The saved runs themselves are not changed.
    assert all(r["accepted"] for r in m4_runs)


def test_the_bench_refuses_any_load_in_m1_mini_mode(capsys):
    with pytest.raises(SystemExit) as e:
        bb.main(["--service", "grok", "--browser-profile", "default", "--stamp", "x", "--any-load",
                 "--host-mode", "m1-mini"])
    assert e.value.code == 2
    assert "--any-load does not apply with --host-mode m1-mini" in capsys.readouterr().err


def test_the_bench_wait_in_each_mode(monkeypatch):
    class Args:
        idle_wait = -1  # never sleep: decide on the first snapshot
    snap = {}
    monkeypatch.setattr(bb.guard, "host_load", lambda: copy.deepcopy(snap))
    snap.update(M1)
    bb.wait_until_idle(Args, EVERYDAY)  # loaded m1-mini: starts at once
    with pytest.raises(TimeoutError, match="> 2.50"):
        bb.wait_until_idle(Args, bb.guard.IdleThreshold())  # m4 rule: busy
    snap.update(memory_pressure="critical")
    with pytest.raises(TimeoutError, match="m1-mini memory pressure is critical"):
        bb.wait_until_idle(Args, EVERYDAY)
    snap.clear()
    snap.update(IDLE)
    with pytest.raises(TimeoutError, match="is 'm4', not m1-mini"):
        bb.wait_until_idle(Args, EVERYDAY)  # m1-mini mode on another host never starts
    bb.wait_until_idle(Args, bb.guard.IdleThreshold())


def test_the_checker_cli_takes_the_host_mode(tmp_path, capsys):
    m1_export(tmp_path)
    path = str(tmp_path / "results" / "2026-11-03-m4-browser-grok.json")
    # (latency/README.md links an export of this name, the 2026-11-03 m4 Grok one.)
    assert check.main(["--host-mode", "m1-mini", path]) == 0
    out = capsys.readouterr().out
    assert out.rstrip().endswith("PASS") and "m1-mini mode: " in out
    assert check.main([path]) == 1
    assert "the export is an m1-mini export, checked with --host-mode m4" in capsys.readouterr().out


# --------------------------------------------------------------------------
# m1-mini load limit (--max-load; decided 2026-11-17 by Zahary Karadjov) and --chrome
# --------------------------------------------------------------------------

# m1-mini within the operator's "load at most 16".
M1_CALM = dict(M1, loadavg=[12.4, 10.1, 9.8])


def calm_export(tmp_path, **kw):
    return export(tmp_path, service="grok", load=M1_CALM, host_mode="m1-mini", **kw)


def test_max_load_makes_the_bench_wait_on_m1_mini(monkeypatch):
    class Args:
        idle_wait = -1  # never sleep: decide on the first snapshot
        max_load = 16.0
    snap = dict(M1)  # load 47.9
    monkeypatch.setattr(bb.guard, "host_load", lambda: copy.deepcopy(snap))
    with pytest.raises(TimeoutError, match=r"load now 47.90 > --max-load 16"):
        bb.wait_until_idle(Args, EVERYDAY)
    snap.update(loadavg=[16.0, 20.0, 20.0])  # at the limit: starts
    bb.wait_until_idle(Args, EVERYDAY)
    Args.max_load = None  # without it, m1-mini mode has no load limit
    snap.update(M1)
    bb.wait_until_idle(Args, EVERYDAY)


def test_max_load_rejects_a_run_recorded_above_it():
    assert bb.run_reasons(EVERYDAY, "measurement", run("grok", "question", 1, load=M1_CALM), 16.0) == []
    over = bb.run_reasons(EVERYDAY, "measurement", run("grok", "question", 1, load=M1), 16.0)
    assert over == ["conductor host load before 47.90 > --max-load 16"]
    # The limit is inclusive: a run that started at exactly L counts.
    at = run("grok", "question", 1, load=dict(M1_CALM, loadavg=[16.0, 10.0, 9.0]))
    assert bb.run_reasons(EVERYDAY, "measurement", at, 16.0) == []
    # Only the load before the run is limited; the load after it is recorded.
    after = run("grok", "question", 1, load=M1_CALM)
    after["load_after"] = copy.deepcopy(M1)
    assert bb.run_reasons(EVERYDAY, "measurement", after, 16.0) == []


def test_an_export_with_max_load_records_and_rechecks_it(tmp_path):
    assert calm_export(tmp_path, max_load=16.0) == []
    doc = json.loads((tmp_path / "results" / "2026-11-03-m4-browser-grok.json").read_text())
    assert doc["max_load"] == 16.0
    md = (tmp_path / "results" / "2026-11-03-m4-browser-grok.md").read_text()
    assert "Load limit: each run started with m1-mini's 1-minute load at most 16" in md

    # A run above the limit smuggled into the export fails the checker.
    def smuggle(d):
        d["runs"][0]["load_before"]["loadavg"][0] = 17.5
    problems = calm_export(tmp_path, max_load=16.0, mutate=smuggle)
    assert any("load before 17.50 > --max-load 16" in p for p in problems), problems
    # The bench's own export drops such runs as well (judged again under max_load).
    doc = bb.build_export("grok", STAMP, 3, [run("grok", "question", 1, load=M1)], host_mode="m1-mini",
                          max_load=16.0)
    assert doc["runs"] == [] and doc["rejected"][0]["rejected"] == [
        "conductor host load before 47.90 > --max-load 16"]


@pytest.mark.parametrize("value, mode, expected", [
    (0, "m1-mini", "max_load 0 is not a positive load"),
    ("16", "m1-mini", "max_load '16' is not a positive load"),
    (16.0, "m4", "max_load (--max-load) applies only to an m1-mini measurement"),
])
def test_the_checker_refuses_a_bad_max_load(tmp_path, value, mode, expected):
    def setit(d):
        d["max_load"] = value
    load = M1_CALM if mode == "m1-mini" else IDLE
    assert expected in export(tmp_path, service="grok", load=load, host_mode=mode, mutate=setit)


@pytest.mark.parametrize("argv, expected", [
    (["--service", "grok", "--browser-profile", "default", "--stamp", "x", "--max-load", "16"],
     "--max-load applies with --host-mode m1-mini"),
    (["--service", "grok", "--browser-profile", "default", "--stamp", "x", "--host-mode", "m1-mini",
      "--max-load", "0"], "--max-load must be a positive load"),
    (["--service", "local-test", "--stamp", "x", "--chrome"], "--chrome is for provider runs"),
])
def test_the_bench_cli_refuses(capsys, argv, expected):
    with pytest.raises(SystemExit) as e:
        bb.main(argv)
    assert e.value.code == 2
    assert expected in capsys.readouterr().err


def test_chrome_reaches_the_driver(tmp_path, monkeypatch):
    tsx = tmp_path / "tsx"
    tsx.write_text("")
    monkeypatch.setattr(bb, "TSX", tsx)
    monkeypatch.setattr(bb.shutil, "which", lambda name: "/usr/bin/node")

    class Args:
        service, reply_timeout, browser_profile, headed, chrome = "grok", 60, "default", False, True
    argv = bb.driver_argv(Args, tmp_path / "u.wav", tmp_path)
    assert argv.count("--chrome") == 1 and "--headed" not in argv
    Args.chrome = False
    assert "--chrome" not in bb.driver_argv(Args, tmp_path / "u.wav", tmp_path)


def test_a_reply_heard_before_the_end_of_speech_is_rejected():
    # 2026-11-17, Grok smalltalk r1: a 0.12 s sound 1.16 s before the end of speech was taken as the reply.
    early = run("grok", "smalltalk", 1, load=M1_CALM, first=-1.16)
    assert "the first audible reply (-1.16 s) is not after the end of speech" in \
        bb.run_reasons(EVERYDAY, "measurement", early, 16.0)
    # A saved run accepted before this rule is judged again, so the bench runs the case again.
    early["accepted"], early["rejected"] = True, []
    assert bb.judged([early], EVERYDAY, "measurement", 16.0)[0]["accepted"] is False
    # The boundary: a reply that starts at the end of speech is not after it; one 10 ms later is.
    at_end = run("grok", "smalltalk", 1, load=M1_CALM, first=0.0)
    assert "the first audible reply (0.00 s) is not after the end of speech" in \
        bb.run_reasons(EVERYDAY, "measurement", at_end, 16.0)
    assert bb.run_reasons(EVERYDAY, "measurement", run("grok", "smalltalk", 1, load=M1_CALM, first=0.01), 16.0) == []


def test_the_bench_runs_again_a_case_whose_saved_run_the_current_rules_reject(monkeypatch):
    # bench() itself, not only judged(): a saved run its bench accepted before
    # the early-reply rule existed must not let bench() skip the case. The
    # driver (run_once) and the host snapshot are replaced, as in the wait
    # tests: a real run is a browser launch and a test cannot choose the load.
    early = run("grok", "smalltalk", 1, load=M1_CALM, first=-1.16)
    early["accepted"], early["rejected"] = True, []  # the verdict saved by the earlier bench
    good = run("grok", "smalltalk", 1, load=M1_CALM)
    good["rejected"], good["accepted"] = [], True
    saved, calls = [early], []
    monkeypatch.setattr(bb, "load_runs", lambda stamp, service: copy.deepcopy(saved))
    monkeypatch.setattr(bb.guard, "host_load", lambda: copy.deepcopy(M1_CALM))

    def fake_run_once(args, utt, rep, attempt, threshold):
        calls.append((utt, rep, attempt))
        return dict(copy.deepcopy(good), attempt=attempt)
    monkeypatch.setattr(bb, "run_once", fake_run_once)

    class Args:
        service, any_load, stamp, utts, repeat = "grok", False, STAMP, ["smalltalk"], 1
        attempts, idle_wait, max_load = 2, -1, 16.0
    assert bb.bench(Args, EVERYDAY) == 0
    assert calls == [("smalltalk", 1, 2)]  # run again, as the attempt after the saved one
    # Control: a saved run the current rules accept makes bench() skip the case.
    saved[:], calls[:] = [good], []
    assert bb.bench(Args, EVERYDAY) == 0 and calls == []
