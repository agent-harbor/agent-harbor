# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brain bench on a browser voice path (brain_bench.py --browser,
browser_brain.py, check_brain_results.py --browser; VMP-M11: the time from
the end of speech to the brain's answer being spoken, on the browser paths).

- The question's WAV goes through the browser voice backend's driver to a
  web voice mode; the bench asks the brain at the true end of speech the
  driver reports live, and the driver types the brain's note, in the
  conductor's template, into the same voice conversation once the page's
  reply has been quiet for the conductor's grace. The run's note_audible is
  the page's answer to the note, checked here against the delays this test
  sets: the brain's (a scripted 1.2 s) and the page's (its fixed 0.3 s
  before answering a typed message).
- A brain with nothing to add is an unanswered result: nothing is typed, the
  run is accepted. A provider refusal of the brain's turn is never typed,
  and the bench stops with exit 5 as on the gpu path.
- The export passes check_brain_results.py --browser local-test, and the
  checker refuses an export whose records show the note typed elsewhere, out
  of the conductor's order, other than the brain gave it, or whose spoken
  summary was not computed from the runs.

What is real: brain_bench.main (the lock, the plan, run_one, the export) and
bench.wait_until_idle with guard's m1-mini threshold; browser_brain (the
conductor's BrainClient, the live events, the stdin hand-over);
browser-voice-turn.ts with Chromium (Playwright's headless shell, the local
page's posture), its fake microphone fed a `say -o` WAV, the in-page output
tap, the side channel's typing and the audio-device monitor; brain.py as its
own process with --trace over stdio ACP; check_brain_results.

Doubles, and why each is justified:
- the local voice test page (electron-app/.../voice/local-test-page/) in
  place of Grok and ChatGPT: provider runs need the operator's signed-in
  profile and an approved run on m1-mini (VMP-M7), and nobody knows when a
  provider answers. The page accepts a message typed during voice mode and
  answers it aloud after a fixed delay, as those pages were observed to,
  which is what lets this test check note_audible against known timing;
- fake_acp_agent.py in place of Claude Code (as test_brain_limit.py, whose
  header has the details): it answers the branch question with a fixed note
  after a scripted 1.2 s delay, refuses on cue, and costs no subscription;
- a script in place of brain/run.sh, which only enters the dev shell;
- guard's host snapshot fixed at m1-mini-shaped values, and the talker
  host's load and /health as tripwires: the host running the test is not
  under test, and a browser run must not read a talker host.
Nothing is played aloud: the browser runs muted with its output disabled,
and the WAVs are made with `say -o`.
"""

import json
import os
import shutil
import stat
import sys
from pathlib import Path

import pytest

import bench
import brain_bench
import browser_bench
import browser_brain
import check_brain_results as checker
import guard

HERE = Path(__file__).resolve().parent
BRAIN = HERE.parents[1] / "brain" / "brain.py"
FAKE_AGENT = HERE.parents[1] / "conductor" / "tests" / "fake_acp_agent.py"
NOTE = "The platform repo is on the dev branch."
REPOS_NOTE = "There are three: platform, infra and agent-harbor."
BRAIN_DELAY = 1.2
LIMIT = "You've hit your weekly limit · resets Nov 13 at 8pm (Europe/Sofia)"
M1 = {"host": "m1-mini", "at": 1.0, "loadavg": [12.0, 10.0, 10.0], "ncpu": 10, "memory_pressure": "warning",
      "memory_free_pct": 29, "swap_used_mb": 100.0}


def playwright_browsers():
    path = os.environ.get("PLAYWRIGHT_BROWSERS_PATH") or str(Path.home() / "Library/Caches/ms-playwright")
    return Path(path).is_dir()


# The end-to-end tests only; the rest need no browser.
needs_browser = pytest.mark.skipif(
    sys.platform != "darwin" or not shutil.which("node") or not browser_bench.TSX.exists()
    or not playwright_browsers(),
    reason="macOS (say -o, the audio-device monitor), node, the repository's yarn install and a Playwright "
           "Chromium (PLAYWRIGHT_BROWSERS_PATH) are needed")


def executable(path, text):
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def tripwire(what):
    def fail(*args, **kwargs):
        raise AssertionError(f"a browser run read {what}")
    return fail


@pytest.fixture
def browser_env(tmp_path, monkeypatch):
    """A bench on m1-mini whose talker is the local test page and whose brain
    is brain.py over the scripted agent; returns run(script, *bench args) ->
    (exit code, printed output, out dir, export stem)."""
    workspace = tmp_path / "workspace"
    (workspace / "platform" / ".git").mkdir(parents=True)
    (workspace / "platform" / ".git" / "HEAD").write_text("ref: refs/heads/dev\n")
    for repo in ("infra", "agent-harbor"):
        (workspace / repo / ".git").mkdir(parents=True)
    script = tmp_path / "script.json"
    brain_run = executable(tmp_path / "brain-run.sh",
                           f'#!/usr/bin/env bash\nexec "{sys.executable}" "{BRAIN}" "$@" '
                           f'--agent-command "{sys.executable} {FAKE_AGENT}"\n')
    monkeypatch.setattr(brain_bench, "BRAIN_RUN", brain_run)
    monkeypatch.setattr(bench, "BENCH_CACHE", tmp_path / "cache")
    monkeypatch.setattr(browser_bench, "CACHE", tmp_path / "cache" / "browser")
    monkeypatch.setattr(guard, "host_load", lambda: dict(M1))
    monkeypatch.setattr(guard, "server_load", tripwire("the talker host's load"))
    monkeypatch.setattr(guard, "talker_health", tripwire("the talker's /health"))
    monkeypatch.setattr(bench, "wait_for_talker", tripwire("the gpu talker's probe"))
    monkeypatch.setenv("FAKE_ACP_SCRIPT", str(script))
    monkeypatch.setenv("FAKE_ACP_LOG", str(tmp_path / "agent.jsonl"))
    out = tmp_path / "cache" / "results"
    stem = tmp_path / "export" / "x"

    def run(rules, *argv, capsys):
        script.write_text(json.dumps(rules))
        monkeypatch.setattr(sys, "argv", ["brain_bench.py", "--host-mode", "m1-mini", "--repeat", "1",
                                          "--utts", "branch", "--variants", "early-facts", "--stamp", "t",
                                          "--out", str(out), "--workspace", str(workspace),
                                          "--brain-start-wait", "60", "--browser", "local-test",
                                          "--reply-timeout", "20", "--max-wait", "30", "--note-reply-wait", "8",
                                          "--attempts", "1", "--export", str(stem), *argv])
        rc = brain_bench.main()
        return rc, capsys.readouterr().out, out, stem

    return run


def readme_for(stem):
    readme = stem.parent / "README.md"
    readme.write_text(f"see [x]({stem.with_suffix('.md').name})\n")
    return readme


def check(js, readme, **kw):
    return checker.check(js, 1, readme, "m1-mini", None, ["early-facts"], kw.get("browser", "local-test"))


@needs_browser
def test_the_note_is_typed_into_the_voice_conversation_and_its_answer_timed(browser_env, capsys):
    rules = {"rules": [{"match": "branch", "reply": f"NOTE: {NOTE}", "delay": BRAIN_DELAY},
                       {"match": "repositories", "reply": f"NOTE: {REPOS_NOTE}"}], "default": "NOTHING"}
    # Both questions, so that the export is a whole early-facts export the checker can pass.
    # Paced (0.5-1 s here, for speed): the second conversation waits, and both pauses are recorded.
    rc, printed, out, stem = browser_env(rules, "--utts", "branch,repos", "--pace", "0.5-1", capsys=capsys)
    assert rc == 0, printed
    data = json.loads((out / "runs" / "t-brain-early-facts-branch-r1.json").read_text())
    b = data["bench"]
    assert b["accepted"], b["rejected"]
    assert b["config"] == {"path": "browser-local-test"}
    for field in ("server_before", "server_after", "talker_health_before"):
        assert guard.is_cloud(b[field]) and b[field]["cloud"] == "browser-local-test"
    m = brain_bench.measure(data, data["brain_trace"], b["expected"])
    assert m["answered"] and m["note"] == NOTE
    fe = data["utterances"][0]["from_true_end"]
    turn = data["browser"]["turn"]
    note = turn["brain_note"]

    # Asked once, at the true end of speech the driver reported live.
    (req,) = data["brain_requests"]
    assert req["events"][-1] == {"type": "user", "text": brain_bench.UTTERANCES["branch"]}
    assert 0 <= fe["brain_sent"] <= browser_brain.ASK_TOLERANCE_SECS
    assert abs(data["browser"]["live_true_end"] - turn["stages"]["true_speech_end"]) < 0.01
    # The brain's note came after its scripted delay.
    assert BRAIN_DELAY <= m["first_useful"] < BRAIN_DELAY + 3.0, m["first_useful"]

    # Typed as the conductor would hand it over: its template, once the
    # brain was done and the page's reply had been quiet for the grace.
    assert data["browser"]["typed"] == note["text"] == browser_brain.typed_note(NOTE)
    assert note["text"].startswith("[from the agent] The platform repo is on the dev branch. (Tell the user")
    assert fe["note_injected"] >= fe["brain_done"] - 0.01
    assert fe["note_injected"] >= fe["reply_last_audible"] + browser_brain.NOTE_GRACE_SECS - 0.01
    assert fe["audible_playback"] == fe["reply_first_audible"] < fe["reply_last_audible"] < fe["note_injected"]
    sc = note["side_channel"]
    assert sc["voice_active_before"] and sc["voice_active_after"] and sc["in_conversation"]
    assert sc["answered_audibly"] and note["audible_while_typing"] is False

    # note_audible is the page's answer to the note: its fixed delay after
    # the send, plus the answer WAV's leading silence, within the tap's
    # windows and the page's timers.
    lead = speech_onset(browser_bench.CACHE / "local-note-reply.wav")
    delay = browser_brain.LOCAL_NOTE_REPLY_DELAY_MS / 1000
    gap = fe["note_audible"] - fe["note_sent"]
    assert delay + lead - 0.03 <= gap <= delay + lead + 0.35, (gap, delay, lead)
    assert fe["note_sent"] > fe["note_injected"]

    # The export, and its check.
    js = stem.with_suffix(".json")
    doc = json.loads(js.read_text())
    assert doc["browser"] == "local-test" and doc["browser_path"]["kind"] == "functional"
    spoken = doc["spoken"][0]
    assert [s["utt"] for s in doc["spoken"]] == ["branch", "repos"] and [s["spoken"] for s in doc["spoken"]] == [1, 1]
    assert spoken["note_audible_median"] == round(fe["note_audible"], 3)
    assert doc["pace"] == [0.5, 1.0]
    assert [r["paused_s"] for r in doc["runs"]].count(0.0) == 1
    assert all(r["paused_s"] == 0.0 or 0.5 <= r["paused_s"] <= 1.0 for r in doc["runs"]), doc["runs"]
    md = js.with_suffix(".md").read_text()
    assert "- Pacing: before every conversation after the first, a random pause of 0.5–1 s" in md
    assert "## The brain's answer spoken" in md and "Functional, not a latency measurement" in md
    readme = readme_for(stem)
    assert check(js, readme) == []
    assert checker.main([str(js), "--repeat", "1", "--readme", str(readme), "--host-mode", "m1-mini",
                         "--browser", "local-test", "--variants", "early-facts"]) == 0
    assert "spoken early-facts/branch: first audible" in capsys.readouterr().out

    # The checker refuses the same export with any of these records changed.
    def tampered(change):
        bad = json.loads(js.read_text())
        change(bad, bad["runs"][0])
        path = js.with_name("bad.json")
        path.write_text(json.dumps(bad))
        shutil.copy(js.with_suffix(".md"), path.with_suffix(".md"))
        return check(path, readme_for(path))

    def note_of(run):
        return run["browser"]["turn"]["brain_note"]

    cases = {
        # a new chat: voice mode was not on when the note was typed
        "voice mode off": (lambda d, r: note_of(r)["side_channel"].update(voice_active_before=False),
                           "not typed into the live voice conversation"),
        "not in the conversation": (lambda d, r: note_of(r)["side_channel"].update(in_conversation=False),
                                    "did not join the voice conversation"),
        "another text typed": (lambda d, r: note_of(r).update(text="[from the agent] something else"),
                               "the note was not typed"),
        "typed during the reply": (lambda d, r: note_of(r).update(quiet_since=note_of(r)["injected_at"] - 0.1),
                                   "without 0.6 s of quiet"),
        "audio while typing": (lambda d, r: note_of(r).update(audible_while_typing=True),
                               "played audio while the note was typed"),
        "asked late": (lambda d, r: r["brain_requests"][0].update(sent=r["brain_requests"][0]["sent"] + 0.5),
                       "not at it"),
        "no answer aloud": (lambda d, r: r["browser"]["turn"]["from_true_end"].update(note_first_audible=None),
                            "did not answer the note aloud"),
        "spoken summary": (lambda d, r: d["spoken"][0].update(note_audible_median=0.5),
                           "spoken summary does not match"),
        "a gpu export": (lambda d, r: d.update(browser=None), "browser talker is none"),
        "pause out of range": (lambda d, r: r.update(paused_s=5.0), "outside the pace"),
        "no pace": (lambda d, r: d.update(pace=None), "without its pacing range"),
    }
    for what, (change, expected) in cases.items():
        problems = tampered(change)
        assert any(expected in p for p in problems), (what, problems)
    # And checked as another browser talker, or without --browser, it fails.
    assert any("checked as grok" in p for p in check(js, readme, browser="grok"))
    assert any("checked as none" in p for p in checker.check(js, 1, readme, "m1-mini", None, ["early-facts"]))


def speech_onset(wav):
    """Seconds of leading silence in a 16-bit PCM WAV (the first 20 ms window above RMS 300)."""
    import array
    import wave

    with wave.open(str(wav)) as w:
        rate = w.getframerate()
        samples = array.array("h", w.readframes(w.getnframes()))
    n = int(rate * 0.02)
    for i in range(0, len(samples) - n, n):
        window = samples[i:i + n]
        if (sum(x * x for x in window) / n) ** 0.5 > 300:
            return i / rate
    raise AssertionError(f"{wav}: no audible window")


@needs_browser
def test_a_brain_with_nothing_to_add_is_an_unanswered_result_and_nothing_is_typed(browser_env, capsys):
    rc, printed, out, stem = browser_env({"rules": [], "default": "NOTHING"}, capsys=capsys)
    assert rc == 0, printed
    data = json.loads((out / "runs" / "t-brain-early-facts-branch-r1.json").read_text())
    assert data["bench"]["accepted"], data["bench"]["rejected"]
    note = data["browser"]["turn"]["brain_note"]
    assert data["browser"]["typed"] is None and note["text"] is None and note["not_typed"] == "no note"
    assert data["utterances"][0]["from_true_end"]["note_audible"] is None
    doc = json.loads(stem.with_suffix(".json").read_text())
    assert doc["spoken"][0]["spoken"] == 0 and doc["summary"][0]["answered"] == 0
    # The export checks but for the question this run left out.
    problems = check(stem.with_suffix(".json"), readme_for(stem))
    assert problems and all("repos" in p for p in problems), problems


@needs_browser
def test_a_refused_brain_turn_is_never_typed_and_stops_the_bench(browser_env, capsys):
    rc, printed, out, stem = browser_env({"limit": {"text": LIMIT, "on": "thinker", "error_kind": "rate_limit"},
                                          "default": "NOTHING"}, capsys=capsys)
    assert rc == brain_bench.EXIT_PROVIDER_LIMIT, printed
    assert "STOPPED: the provider's usage limit" in printed and "accepted:" not in printed
    assert not stem.with_suffix(".json").exists()
    (path,) = (out / "runs" / "rejected").glob("t-brain-early-facts-branch-r1-a1.json")
    data = json.loads(path.read_text())
    assert not data["bench"]["accepted"]
    assert any(r.startswith("the provider refused the brain's turn for its usage limit")
               for r in data["bench"]["rejected"]), data["bench"]["rejected"]
    # The refusal never reached the page.
    note = data["browser"]["turn"]["brain_note"]
    assert data["browser"]["typed"] is None and note["text"] is None and note["side_channel"] is None


def test_browser_options_go_together():
    def problem(**kw):
        base = dict(browser=None, cloud=None, variants=None, list=False, browser_profile=None, profile_dir=None,
                    chrome=False, summarize=False, max_load=None, host_mode="m1-mini")
        return brain_bench.browser_args_problem(type("A", (), dict(base, **kw))())

    assert problem(browser="local-test", variants="early-facts") is None
    assert "exclusive" in problem(browser="grok", cloud="gemini", browser_profile="p")
    assert "early variants only" in problem(browser="grok", browser_profile="p")  # all variants: late too
    assert "early variants only" in problem(browser="grok", browser_profile="p", variants="late")
    assert "required for a provider" in problem(browser="grok", variants="early-facts")
    assert problem(browser="grok", variants="early-facts", browser_profile="p", chrome=True, max_load=16) is None
    assert "--chrome is for provider runs" in problem(browser="local-test", variants="early-facts", chrome=True)
    assert "go with --browser" in problem(chrome=True)
    assert "--host-mode m1-mini" in problem(max_load=16, host_mode="m4")
    # Q11 (2026-11-18): ChatGPT and Grok only, and the local page; no Gemini browser path.
    assert browser_brain.SERVICES == ("local-test", "chatgpt", "grok")
    assert "browser-gemini" not in guard.BROWSER_TALKERS
    assert brain_bench.talker_of(type("A", (), {"browser": "grok", "cloud": None, "gpu_talker": "ws://g"})()) \
        == "browser-grok" in guard.BROWSER_TALKERS


def test_the_typed_note_is_the_conductors_template_on_one_line_and_never_a_refusal():
    assert browser_brain.typed_note("a\nb") == ("[from the agent] a b (Tell the user this now, briefly and in "
                                                "your own words.)")
    assert browser_brain.note_to_type(None) is None and browser_brain.note_to_type("  ") is None
    assert browser_brain.note_to_type(LIMIT) is None
    assert browser_brain.note_to_type("Your organization has disabled Claude subscription access for Claude Code") \
        is None
    assert browser_brain.note_to_type(NOTE) == browser_brain.typed_note(NOTE)


def test_a_browser_run_is_judged_without_a_feed_lag_and_a_gpu_run_still_with_one():
    t = guard.EverydayThreshold()
    run = {"rc": 0, "load_before": dict(M1), "load_after": dict(M1), "config": {"path": "browser-grok"},
           "server_before": guard.cloud_talker("browser-grok"), "server_after": guard.cloud_talker("browser-grok"),
           "talker_health_before": guard.cloud_talker("browser-grok"),
           "talker_recovery": {"oom_recoveries": 0, "replays": 0, "oom_failures": 0}}
    assert t.run_reasons(run, {"feed_lag_max": None}) == []
    gemini = dict(run, config={"path": "gemini"}, server_before=guard.cloud_talker("gemini"),
                  server_after=guard.cloud_talker("gemini"), talker_health_before=guard.cloud_talker("gemini"))
    assert t.run_reasons(gemini, {"feed_lag_max": None}) == ["conductor feed lag not recorded"]
    # A browser record does not stand in for another talker's.
    assert any("cloud talker browser-chatgpt" in r for r in
               t.run_reasons(dict(run, config={"path": "browser-chatgpt"}), {}))


def test_a_provider_bench_is_paced_like_a_person_by_default(tmp_path, monkeypatch, capsys):
    """--browser grok without --pace: no pause before the first conversation,
    a PROVIDER_PACE pause (60-180 s) before each later one, recorded per run.
    run_one, the host wait and the sleep are stand-ins: what is under test is
    the plan's pacing, not a conversation (none may reach a provider here)."""
    calls, slept = [], []
    monkeypatch.setattr(bench, "BENCH_CACHE", tmp_path / "cache")
    monkeypatch.setattr(bench, "make_wav", lambda path, text: None)
    monkeypatch.setattr(bench, "wait_until_idle", lambda args, talker, threshold: (dict(M1), {}, {}))
    monkeypatch.setattr(bench, "wait_for_talker", tripwire("the gpu talker's probe"))
    monkeypatch.setattr(brain_bench.time, "sleep", slept.append)

    def run_one(name, variant, utt, k, args, env, threshold, ready, paused=None):
        calls.append((name, paused))
        return None, {"bench": {"accepted": True, "rejected": [], "limit": None, "expected": None},
                      "brain_trace": []}

    monkeypatch.setattr(brain_bench, "run_one", run_one)
    monkeypatch.setattr(sys, "argv", ["brain_bench.py", "--host-mode", "m1-mini", "--browser", "grok",
                                      "--browser-profile", "p", "--variants", "early-facts", "--repeat", "2",
                                      "--stamp", "t", "--out", str(tmp_path / "out")])
    assert brain_bench.main() == 0, capsys.readouterr().out
    assert [c[0] for c in calls] == ["t-brain-early-facts-branch-r1", "t-brain-early-facts-repos-r1",
                                     "t-brain-early-facts-branch-r2", "t-brain-early-facts-repos-r2"]
    pauses = [c[1] for c in calls]
    assert pauses[0] == 0.0 and slept == pauses[1:], (pauses, slept)
    assert all(brain_bench.PROVIDER_PACE[0] <= p <= brain_bench.PROVIDER_PACE[1] for p in pauses[1:]), pauses
    assert brain_bench.PROVIDER_PACE == (60.0, 180.0)
    # The local page is not paced unless asked; a malformed --pace is refused.
    args = type("A", (), {"browser": "local-test", "pace": None})()
    assert brain_bench.pace_of(args) == (0.0, 0.0)
    for bad in ("60", "180-60", "-1-5", "a-b"):
        with pytest.raises(ValueError):
            brain_bench.parse_pace(bad)


def provider_bench(tmp_path, monkeypatch, limited=()):
    """brain_bench.main as a --browser grok bench, with run_one, the host wait
    and the sleep as stand-ins (as in the test above). The stand-in writes
    each conversation's record where the real run_one does (runs/<name>.json,
    the bench record's paused_s and load_before, its start one conversation
    later each time), so that a later invocation resumes from them and
    brain_bench.reject moves a rejected attempt as it does a real one. A
    conversation in `limited` (by name and attempt) meets the provider's usage
    limit, so the bench stops with EXIT_PROVIDER_LIMIT. Returns a function
    that runs one invocation on a stamp and returns its exit code and its
    conversations, [(name, paused)], with what was slept."""
    out = tmp_path / "out"
    monkeypatch.setattr(bench, "BENCH_CACHE", tmp_path / "cache")
    monkeypatch.setattr(bench, "make_wav", lambda path, text: None)
    monkeypatch.setattr(bench, "wait_until_idle", lambda args, talker, threshold: (dict(M1), {}, {}))
    monkeypatch.setattr(bench, "wait_for_talker", tripwire("the gpu talker's probe"))
    started, calls, slept = [], [], []
    monkeypatch.setattr(brain_bench.time, "sleep", slept.append)

    def run_one(name, variant, utt, k, args, env, threshold, ready, paused=None):
        attempt = brain_bench.last_attempt(args.out, name) + 1
        limit = ({"request": "r1", "message": LIMIT, "kind": "limit"} if (name, attempt) in limited else None)
        record = {"variant": variant, "utt": utt, "repeat": k, "accepted": not limit, "paused_s": paused,
                  "rejected": ["the provider's usage limit"] if limit else [], "limit": limit, "expected": None,
                  "load_before": dict(ready[0], at=1000.0 + 300.0 * len(started))}
        started.append(name)
        calls.append((name, paused))
        (args.out / "runs").mkdir(parents=True, exist_ok=True)
        data = {"bench": record, "brain_trace": []}
        (args.out / "runs" / f"{name}.json").write_text(json.dumps(data))
        return None, data

    monkeypatch.setattr(brain_bench, "run_one", run_one)

    def invocation(stamp):
        calls.clear()
        slept.clear()
        monkeypatch.setattr(sys, "argv", ["brain_bench.py", "--host-mode", "m1-mini", "--browser", "grok",
                                          "--browser-profile", "p", "--variants", "early-facts", "--repeat", "1",
                                          "--stamp", stamp, "--out", str(out)])
        return brain_bench.main(), list(calls), list(slept)

    return out, invocation


def exported_pacing(out, stamp):
    """`stamp`'s pacing records as brain_bench.export writes them: every
    accepted run (runs/) and rejected attempt (runs/rejected/) of the stamp,
    from both invocations, with the fields check_pace reads (run_line copies
    them from the bench record)."""
    def records(folder):
        return [{"name": p.stem, "paused_s": b["paused_s"], "load_before": b["load_before"]}
                for p in sorted(folder.glob(f"{stamp}-brain-*.json"))
                for b in [json.loads(p.read_text())["bench"]]]
    return {"pace": list(brain_bench.PROVIDER_PACE), "runs": records(out / "runs"),
            "rejected": records(out / "runs" / "rejected")}


# A bench stopped by the provider's usage limit (exit 5) and resumed on the
# same --stamp, after the limit has reset: after an accepted run and the
# rejected attempt that met the limit, or after that attempt alone.
RESUMED = {"an accepted run and a rejected attempt": ("t-brain-early-facts-repos-r1", 1),
           "a rejected attempt only": ("t-brain-early-facts-branch-r1", 1)}


@pytest.mark.parametrize("earlier", RESUMED)
def test_a_resumed_provider_bench_paces_its_first_conversation(tmp_path, monkeypatch, capsys, earlier):
    """A provider bench resumed on a stamp with earlier conversations pauses
    within PROVIDER_PACE before its first conversation too, and records it,
    so the export built from both invocations passes the checker's pace check
    (the issue "a resumed provider brain bench starts unpaused, so its export
    fails the pace check"). A fresh stamp's first conversation is still
    unpaused, although other stamps' conversations are in the same cache."""
    lo, hi = brain_bench.PROVIDER_PACE
    out, invocation = provider_bench(tmp_path, monkeypatch, limited={RESUMED[earlier]})
    rc, first, slept = invocation("t")
    assert rc == brain_bench.EXIT_PROVIDER_LIMIT, capsys.readouterr().out
    assert first[0][1] == 0.0 and slept == [p for _, p in first[1:]], (first, slept)

    rc, resumed, slept = invocation("t")
    assert rc == 0, capsys.readouterr().out
    assert resumed[0][0] == RESUMED[earlier][0], resumed
    pauses = [p for _, p in resumed]
    assert all(lo <= p <= hi for p in pauses) and slept == pauses, (resumed, slept)
    doc = exported_pacing(out, "t")
    assert len(doc["runs"]) + len(doc["rejected"]) == len(first) + len(resumed), doc
    assert checker.check_pace(doc, "grok") == [], doc

    # A fresh stamp in the same cache: its first conversation is not paused.
    rc, fresh, slept = invocation("u")
    assert rc == 0, capsys.readouterr().out
    assert fresh[0][1] == 0.0 and slept == [p for _, p in fresh[1:]], (fresh, slept)
    assert checker.check_pace(exported_pacing(out, "u"), "grok") == []

# The checker's pacing rule (Q12, 2026-11-19, the operator: "The results
# checker must enforce the 60-180 s pace between provider conversations, test
# first, so an export with no pauses fails"). These build only the records the
# rule reads, as brain_bench.export writes them: the accepted runs (`runs`),
# the rejected attempts after them (`rejected`), each with its pause
# (`paused_s`) and its start (`load_before.at`, taken after the pause), so
# that the conversations' order is the bench's, not the lists'.
PROVIDERS = ("chatgpt", "grok")


def paced_doc(conversations, pace=brain_bench.PROVIDER_PACE):
    """A browser export's pacing records. `conversations` lists, in the order
    the bench ran them, (name, pause, accepted): a rejected attempt is named
    as brain_bench.reject names it (`<run>-a<attempt>`)."""
    runs, rejected = [], []
    for i, (name, paused, accepted) in enumerate(conversations):
        record = {"name": name, "paused_s": paused, "load_before": dict(M1, at=1000.0 + 300.0 * i)}
        (runs if accepted else rejected).append(record)
    return {"pace": list(pace), "runs": runs, "rejected": rejected}


# The bench's first conversation unpaused, a retry (its first attempt
# rejected) and every later conversation paused within 60-180 s.
WELL_PACED = [("t-brain-early-facts-branch-r1", 0.0, True), ("t-brain-early-facts-repos-r1-a1", 60.0, False),
              ("t-brain-early-facts-repos-r1", 180.0, True), ("t-brain-early-facts-branch-r2", 97.4, True)]


@pytest.mark.parametrize("browser", PROVIDERS)
def test_a_well_paced_provider_export_passes_the_pace_check(browser):
    assert checker.check_pace(paced_doc(WELL_PACED), browser) == []
    # The first conversation may be a rejected attempt: its retry is the second, and paused.
    retried = [("t-brain-early-facts-branch-r1-a1", 0.0, False), ("t-brain-early-facts-branch-r1", 61.0, True)]
    assert checker.check_pace(paced_doc(retried), browser) == []
    # A narrower range within 60-180 s is a provider's pace too.
    assert checker.check_pace(paced_doc(WELL_PACED[:1] + [WELL_PACED[2][:1] + (120.0, True)], pace=(90, 150)),
                              browser) == []


@pytest.mark.parametrize("browser", PROVIDERS)
@pytest.mark.parametrize("pace", [(0, 0), (0, 180), (30, 90), (60, 240), (200, 300)])
def test_a_provider_export_whose_pace_is_not_within_60_180_fails(browser, pace):
    problems = checker.check_pace(paced_doc(WELL_PACED[:1], pace=pace), browser)
    assert any(f"the pace {pace[0]:g}-{pace[1]:g} s is not within" in p for p in problems), problems


@pytest.mark.parametrize("browser", PROVIDERS)
@pytest.mark.parametrize("bad", [0.0, 0.5, 59.9, 180.1, 600.0])
def test_a_provider_conversation_after_the_first_must_pause_60_180(browser, bad):
    # An accepted run, a rejected attempt and a retry: each conversation after the first counts.
    for i in (1, 2, 3):
        name, _, accepted = WELL_PACED[i]
        conversations = list(WELL_PACED)
        conversations[i] = (name, bad, accepted)
        problems = checker.check_pace(paced_doc(conversations), browser)
        assert any(p.startswith(f"{name}: paused {bad:g} s") for p in problems), (i, problems)
        assert len(problems) == 1, problems


@pytest.mark.parametrize("browser", PROVIDERS)
def test_a_provider_export_with_no_pauses_fails(browser):
    unpaused = [(name, 0.0, accepted) for name, _, accepted in WELL_PACED]
    problems = checker.check_pace(paced_doc(unpaused), browser)
    # The first conversation is not paused by the bench; each of the three after it must have been.
    assert [p.split(":")[0] for p in problems] == [name for name, _, _ in WELL_PACED[1:]], problems
    # The order is the bench's (load_before.at), not the export's lists': the
    # unpaused conversation is the third here, though it is the export's first run.
    late = paced_doc(WELL_PACED)
    late["runs"][0]["load_before"]["at"] = 1000.0 + 300.0 * 2.5
    problems = checker.check_pace(late, browser)
    assert any(p.startswith("t-brain-early-facts-branch-r1: paused 0 s") for p in problems), problems
    # A conversation without its start cannot be placed, nor one without its pause judged.
    for change in (lambda r: r.pop("load_before"), lambda r: r.pop("paused_s")):
        doc = paced_doc(WELL_PACED)
        change(doc["runs"][1])
        assert any(p.startswith("t-brain-early-facts-repos-r1:") for p in checker.check_pace(doc, browser))


def test_the_local_test_page_is_exempt_from_the_provider_pace():
    unpaused = [(name, 0.0, accepted) for name, _, accepted in WELL_PACED]
    assert checker.check_pace(paced_doc(unpaused, pace=(0, 0)), "local-test") == []
    quick = [("t-brain-early-facts-branch-r1", 0.0, True), ("t-brain-early-facts-repos-r1", 0.7, True)]
    assert checker.check_pace(paced_doc(quick, pace=(0.5, 1)), "local-test") == []
    # Its own range still holds.
    assert checker.check_pace(paced_doc(quick, pace=(1, 2)), "local-test")
