#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Latency bench for subscription voice through the browser (VMP-M7): the
bench's utterances spoken, through Chromium's fake microphone, into a web
voice mode, and the reply captured from the page (the browser voice backend,
electron-app/src/main/browser-automation/voice/; README.md "Browser voice").

    ./run.sh browser --service local-test --repeat 3 --stamp S --export results/<date>-m4-browser-local
    ./run.sh browser --service grok --browser-profile default \\
        --repeat 3 --stamp S --export results/<date>-m4-browser-grok
    ./run.sh browser --service grok --browser-profile default --any-load \\
        --repeat 3 --stamp S --export results/<date>-m4-browser-grok   # diagnostic
    ./run.sh browser --service grok --browser-profile default --host-mode m1-mini \\
        --repeat 3 --stamp S --export results/<date>-m1-mini-browser-grok   # everyday load
    ./run.sh browser --service grok --browser-profile default --chrome --host-mode m1-mini \\
        --max-load 16 --repeat 3 --stamp S --export results/<date>-m1-mini-browser-grok
    ./run.sh browser --summarize --service local-test --stamp S --export STEM

Stages, per run, from the true end of speech as the conductor bench measures
it (`say -o` utterance; "audible" = a 20 ms window above RMS 300):
end of speech -> first audible reply, -> last audible reply, the last
audible microphone window (a cross-check), and the transcripts the page
shows, where it shows them.

Three kinds of run (and, for a measurement, two host modes):
- **functional** (`--service local-test`): the local test page, which replies
  after its own 0.6 s end-of-turn silence and a 0.3 s delay. It checks the
  backend and the bench end to end; its latency is the page's own constant,
  not a measurement, so it does not wait for an idle host and does not take
  the bench lock (it must never hold up a measuring bench). The load is
  recorded all the same.
- **measurement** (a provider): one bench per host (guard.BenchLock), the
  conductor host's load and memory pressure within guard.IdleThreshold before
  and after each run (the provider's own servers are out of reach), a run
  outside it rejected and run again. That is the default host mode, `m4`.
  With `--host-mode m1-mini` (the operator's answer to Q15, decided
  2026-11-16 by Zahary Karadjov, applying the 2026-11-04 m1-mini decision to
  this bench) the conductor host is judged by guard.EverydayThreshold
  instead: m1-mini's 1-minute load and memory pressure must be recorded
  before and after every run, on m1-mini itself, and no load limit applies;
  the bench stops when m1-mini's memory pressure is critical. The export
  records its host mode and says the figures are everyday-use figures
  (guard.EVERYDAY_LABEL), with the load and memory pressure beside each run;
  `check_browser_results.py --host-mode m1-mini` checks it.
  `--max-load L` (m1-mini mode only; the operator's decision of 2026-11-17
  by Zahary Karadjov, "load at most 16" for the Grok rerun) adds one limit:
  each run starts only once m1-mini's 1-minute load is at most L (the bench
  waits, up to --idle-wait), and a run whose recorded load before it is above
  L is rejected and run again. The export records `max_load`, and the checker
  re-applies it. The load after a run is recorded, not limited.
- **diagnostic** (a provider with --any-load): the same runs at whatever load
  the conductor host has, recorded per run and never a reason to reject a
  run; the export says it is not a latency measurement (the plan's rule:
  latency counts only from an idle host). It takes the bench lock too.

A provider run's browser is the voice backend's `end-user` posture (headed,
offscreen, no automation tells); `--chrome` makes it the installed Google
Chrome (the driver's --chrome, voice-browser.ts installedChromeExecutable)
instead of Playwright's Chromium, the browser an end user has (the
operator's browser policy, decided 2026-11-16 by Zahary Karadjov). Each run
records the browser binary, posture and window it had.

A provider run uses a signed-in browser profile: --browser-profile NAME, the
managed Agent Browser Profile `ah ask --browser-profile NAME` uses (the
driver resolves it and always runs on a copy), or --profile-dir DIR. The
driver checks the login on the page first and never starts voice mode on a
signed-out page; a run whose page was not signed in does not count.

Every run must also be isolated: the page's microphone is Chromium's fake
device, and no process of the browser ran CoreAudio IO (the backend's
audio-device monitor). Nothing is played aloud.

Exit status: 0 every case has an accepted run, 1 a run failed for good,
2 another bench holds the lock, 3 the host stayed busy past --idle-wait (or,
in m1-mini mode, its memory pressure was critical), 4 a case was rejected
--attempts times.
"""

# cspell:ignore afconvert loadavg utts

from __future__ import annotations

import argparse
import copy
import json
import os
import shutil
import socket
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import guard  # noqa: E402

REPO = HERE.parents[2]
DRIVER = REPO / "electron-app" / "scripts" / "browser-voice-turn.ts"
TSX = REPO / "node_modules" / ".bin" / "tsx"
BENCH_CACHE = Path(os.environ.get("LATENCY_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/latency"))
CACHE = BENCH_CACHE / "browser"

SCHEMA = "voice-poc.latency.browser.v1"
SERVICES = ("local-test", "chatgpt", "gemini", "grok")
# The bench's single-turn utterances (bench.UTTERANCES; the barge-in case is
# two turns, which one browser launch per run cannot feed yet).
UTTERANCES = {
    "smalltalk": "How are you doing today?",
    "question": "Which branch is the platform repo on?",
    "long": ("I would like you to look at the conductor in the voice mode prototype, find the place "
             "where the brain notes are scheduled, and tell me whether the grace period before a note "
             "is spoken could be made shorter without talking over the user."),
}
LOCAL_REPLY = "This is the local test page answering your question."
# The local page's behaviour, fixed so a functional export is comparable.
LOCAL_PAGE = {"play": "webaudio", "silence_ms": 600, "reply_delay_ms": 300}
# What a run must show (the checker re-applies it; the file cannot loosen it).
CRITERION = {
    "audible_rms_int16": 300,
    "audible_window_s": 0.02,
    "microphone_label_prefix": "Fake ",
    "silent_output_args": ["--mute-audio", "--disable-audio-output"],
    "local_reply_min_correlation": 0.8,
    "stage_tolerance_s": 0.0015,
}
STAGE_KEYS = ("mic_opened", "input_onset", "true_speech_end", "input_last_audible",
              "reply_first_audible", "reply_last_audible")
FROM_END_KEYS = ("input_last_audible", "reply_first_audible", "reply_last_audible")


HOST_MODES = guard.HOST_MODES


def kind_of(service: str, any_load: bool = False) -> str:
    if service == "local-test":
        return "functional"
    return "diagnostic" if any_load else "measurement"


# --------------------------------------------------------------------------
# inputs
# --------------------------------------------------------------------------

def make_wav(path: Path, text: str) -> None:
    """say -o (never plays anything) to AIFF, then afconvert to 16 kHz PCM16 WAV
    (bench.make_wav; the same files under the shared cache)."""
    if path.exists():
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    aiff = path.with_suffix(".aiff")
    subprocess.run(["say", "-v", "Samantha", "-o", str(aiff), text], check=True)
    subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(aiff), str(path)], check=True)
    aiff.unlink()


def utterance_wav(name: str) -> Path:
    p = BENCH_CACHE / "utts" / f"{name}.wav"
    make_wav(p, UTTERANCES[name])
    return p


def local_reply_wav() -> Path:
    p = CACHE / "local-reply.wav"
    make_wav(p, LOCAL_REPLY)
    return p


# --------------------------------------------------------------------------
# one run
# --------------------------------------------------------------------------

def driver_argv(args, utt_wav: Path, run_dir: Path) -> list[str]:
    node = shutil.which("node")
    if not node:
        raise SystemExit("node is not on PATH (the repository's dev shell, or Homebrew's)")
    if not TSX.exists():
        raise SystemExit(f"{TSX} is missing: run `yarn install` at the repository root")
    argv = [node, str(TSX), str(DRIVER), "--service", args.service, "--wav", str(utt_wav),
            "--report-json", str(run_dir / "report.json"), "--out-dir", str(run_dir),
            "--reply-timeout-ms", str(int(args.reply_timeout * 1000))]
    if args.service == "local-test":
        argv += ["--reply-wav", str(local_reply_wav()), "--play", LOCAL_PAGE["play"],
                 "--silence-ms", str(LOCAL_PAGE["silence_ms"]),
                 "--reply-delay-ms", str(LOCAL_PAGE["reply_delay_ms"]), "--reply-text", LOCAL_REPLY]
    elif args.browser_profile:
        argv += ["--browser-profile", args.browser_profile]
    else:
        argv += ["--profile-dir", str(args.profile_dir)]
        if args.copy_profile:
            argv.append("--copy-profile")
    if args.headed:
        argv.append("--headed")
    if getattr(args, "chrome", False):
        argv.append("--chrome")
    return argv


def compact(report: dict) -> dict:
    """What an export keeps of a driver report."""
    ev = report.get("evidence") or {}
    devices = ev.get("audio_devices") or {}
    procs = (devices.get("processes") or {})
    reply = report.get("reply") or {}
    return {
        "ok": report.get("ok"), "problems": report.get("problems") or [],
        "login": report.get("login"),
        "profile_source": report.get("profile_source"),
        "speech_s": (report.get("input") or {}).get("speech_s"),
        "stages": {k: (report.get("stages") or {}).get(k) for k in STAGE_KEYS},
        "from_true_end": report.get("from_true_end") or {},
        "reply_audible_s": reply.get("audible_s"), "reply_match": reply.get("match"),
        "reply_sources": [s.get("kind") for s in reply.get("sources") or []],
        "transcript": report.get("transcript") or {},
        "controls_verification": report.get("controls_verification"),
        "evidence": {
            "microphone_labels": ev.get("microphone_labels") or [],
            "no_real_audio_device": ev.get("no_real_audio_device"),
            "audio_processes_available": procs.get("available"),
            "audio_process_samples": procs.get("samples"),
            "host_audio_processes": [p.get("command") for p in procs.get("running") or []],
            "args": ev.get("args") or [],
            "recorder": ev.get("recorder"), "headless": ev.get("headless"),
            "browser": ev.get("browser"), "posture": ev.get("posture"), "window": ev.get("window"),
        },
    }


# What a provider run's profile may be (the driver's report, turn-cli.ts
# ProfileSource): a copy of a managed profile's session store as `ah ask`'s
# engine resolves it (managed-profile.ts), or an operator's --profile-dir.
VALID_PROFILE_SOURCES = ({"kind": "managed", "store": "root"}, {"kind": "managed", "store": "default"},
                         {"kind": "profile-dir"})


def run_reasons(threshold: guard.IdleThreshold, kind: str, run: dict, max_load: float | None = None) -> list[str]:
    """Why a finished run does not count (empty: it counts). `max_load`: a
    measurement's limit on the conductor host's 1-minute load before the run
    (--max-load), or None."""
    out = turn_reasons(kind, run)
    for k in ("load_before", "load_after"):
        if "loadavg" not in (run.get(k) or {}):
            out.append(f"conductor host {k} not recorded")
    if kind == "measurement":
        # IdleThreshold (m4): within its load and memory-pressure limits.
        # EverydayThreshold (m1-mini): load and memory pressure recorded, on
        # m1-mini, with no limit (the module docstring).
        out += threshold.host_reasons(run.get("load_before"), "before")
        out += threshold.host_reasons(run.get("load_after"), "after")
        before = load_of(run, "load_before")
        if max_load is not None and isinstance(before, (int, float)) and before > max_load:
            out.append(f"conductor host load before {before:.2f} > --max-load {max_load:g}")
    return out


def turn_reasons(kind: str, run: dict) -> list[str]:
    """Why a finished turn does not count, whatever the host's load (empty: it
    counts): the driver failed or reported problems, the reply came before the
    end of speech, the microphone was not the fake device or a real audio
    device ran, the browser was not silenced, or (a provider) the page was not
    signed in or the profile is not recorded. `run` is a `compact()` driver
    report with the driver's exit (`rc`). Shared with the brain bench's
    browser path (browser_brain.py)."""
    out = []
    if run.get("rc") not in (0, 1):
        out.append(f"driver exit {run.get('rc')}")
    if not run.get("ok"):
        out.extend(run.get("problems") or ["the turn failed"])
    # Sound the page made before the user stopped speaking is not a reply to
    # the utterance (Grok's voice-mode chime, heard late, did this on
    # 2026-11-17); the checker's stage order refuses it, so the bench must too.
    first = (run.get("from_true_end") or {}).get("reply_first_audible")
    if isinstance(first, (int, float)) and first <= 0:
        out.append(f"the first audible reply ({first:.2f} s) is not after the end of speech")
    ev = run.get("evidence") or {}
    labels = ev.get("microphone_labels") or []
    if not labels or any(not lab.startswith(CRITERION["microphone_label_prefix"]) for lab in labels):
        out.append(f"microphone not the fake device: {labels}")
    if ev.get("no_real_audio_device") is not True:
        out.append("not shown that no real audio device ran")
    if any(a not in (ev.get("args") or []) for a in CRITERION["silent_output_args"]):
        out.append("the browser was not started with the silent-output switches")
    if kind != "functional" and run.get("login") != "authenticated":
        out.append(f"the provider page was not signed in (login check: {run.get('login')})")
    if kind != "functional" and run.get("profile_source") not in VALID_PROFILE_SOURCES:
        out.append(f"the profile the run used is not recorded as the engine's session store or a "
                   f"profile directory: {run.get('profile_source')}")
    return out


def judged(runs: list[dict], threshold: guard.IdleThreshold, kind: str, max_load: float | None = None) -> list[dict]:
    """Copies of saved runs, each judged again by `run_reasons` under the
    export's kind and host mode, so an export's accepted runs are exactly
    those its own rules accept (a run saved by a bench of another mode or
    kind, --summarize'd into this export, is not carried in on that bench's
    verdict)."""
    out = []
    for r in runs:
        r = copy.deepcopy(r)
        r["rejected"] = run_reasons(threshold, kind, r, max_load)
        r["accepted"] = not r["rejected"]
        out.append(r)
    return out


def run_once(args, utt: str, rep: int, attempt: int, threshold) -> dict:
    name = f"{args.stamp}-{args.service}-{utt}-r{rep}"
    run_dir = CACHE / "runs" / f"{name}-a{attempt}"
    if run_dir.exists():
        shutil.rmtree(run_dir)
    run_dir.mkdir(parents=True)
    argv = driver_argv(args, utterance_wav(utt), run_dir)
    before = guard.host_load()
    t0 = time.time()
    try:
        proc = subprocess.run(argv, cwd=REPO, capture_output=True, text=True, timeout=args.reply_timeout + 120)
        rc, stderr = proc.returncode, proc.stderr
    except subprocess.TimeoutExpired as e:
        rc, stderr = "timeout", (e.stderr or b"").decode(errors="replace") if isinstance(e.stderr, bytes) else (e.stderr or "")
    after = guard.host_load()
    (run_dir / "driver.log").write_text(stderr or "")
    run = {"name": name, "service": args.service, "utt": utt, "repeat": rep, "attempt": attempt, "rc": rc,
           "wall": round(time.time() - t0, 2), "load_before": before, "load_after": after}
    try:
        run.update(compact(json.loads((run_dir / "report.json").read_text())))
    except (OSError, ValueError) as e:
        run.update({"ok": False, "problems": [f"no report: {e}; {(stderr or '').strip()[-300:]}"]})
    run["rejected"] = run_reasons(threshold, kind_of(args.service, args.any_load), run, args.max_load)
    run["accepted"] = not run["rejected"]
    (run_dir / "run.json").write_text(json.dumps(run, indent=1) + "\n")
    # The recordings are a few hundred kB each; keep them only on request.
    if not args.keep_wav:
        for w in run_dir.glob("*.wav"):
            w.unlink()
    return run


def load_runs(stamp: str, service: str) -> list[dict]:
    runs = []
    for p in sorted((CACHE / "runs").glob(f"{stamp}-{service}-*/run.json")):
        try:
            runs.append(json.loads(p.read_text()))
        except (OSError, ValueError):
            continue
    return runs


def wait_until_idle(args, threshold) -> None:
    """Wait until the conductor host may start a measured run. IdleThreshold:
    idle; EverydayThreshold: its load recorded on m1-mini (no limit unless
    --max-load), and raise at once when m1-mini's memory pressure is critical
    (stop_reasons)."""
    started = time.time()
    while True:
        host = guard.host_load()
        stop = threshold.stop_reasons(host)
        if stop:
            raise TimeoutError("; ".join(stop))
        reasons = threshold.host_reasons(host, "now")
        max_load = getattr(args, "max_load", None)
        load = (host.get("loadavg") or [None])[0]
        if max_load is not None and isinstance(load, (int, float)) and load > max_load:
            reasons.append(f"conductor host load now {load:.2f} > --max-load {max_load:g}")
        if not reasons:
            return
        if time.time() - started > args.idle_wait:
            raise TimeoutError("; ".join(reasons))
        print(f"    waiting for idle: {'; '.join(reasons)}", flush=True)
        time.sleep(15)


# --------------------------------------------------------------------------
# export
# --------------------------------------------------------------------------

def summarize(runs: list[dict]) -> dict:
    """Per utterance: accepted runs and end of speech -> first audible reply
    (median, min, max); and the load range over every accepted run."""
    out = {"utterances": {}}
    accepted = [r for r in runs if r.get("accepted")]
    for utt in UTTERANCES:
        vals = [r["from_true_end"]["reply_first_audible"] for r in accepted
                if r["utt"] == utt and isinstance((r.get("from_true_end") or {}).get("reply_first_audible"), (int, float))]
        out["utterances"][utt] = {
            "runs": len([r for r in accepted if r["utt"] == utt]),
            "first_audible_median": round(statistics.median(vals), 3) if vals else None,
            "first_audible_min": min(vals) if vals else None,
            "first_audible_max": max(vals) if vals else None,
        }
    loads = [load_of(r, k) for r in accepted for k in ("load_before", "load_after")
             if isinstance(load_of(r, k), (int, float))]
    out["load_1min"] = [min(loads), max(loads)] if loads else None
    return out


NOTES = {
    "functional": ("functional: the local test page replies after its own constant delays; the numbers "
                   "check the backend and the bench, they are not a latency measurement"),
    "measurement": "measurement: runs within guard.IdleThreshold on the conductor host",
    "diagnostic": ("diagnostic: provider runs at whatever load the conductor host had (recorded per run); "
                   "not a latency measurement, which needs runs within guard.IdleThreshold"),
}
# A measurement in m1-mini mode (Q15, decided 2026-11-16 by Zahary Karadjov).
EVERYDAY_NOTE = ("measurement, m1-mini everyday load: runs within guard.EverydayThreshold on the conductor host "
                 "(m1-mini's load and memory pressure recorded before and after every run, no limit)")


def note_of(kind: str, host_mode: str = "m4") -> str:
    """The note an export of `kind` in `host_mode` must carry."""
    return EVERYDAY_NOTE if kind == "measurement" and host_mode == "m1-mini" else NOTES[kind]


def runs_host(runs: list[dict]) -> str:
    """The conductor host the runs' load records name when they all name the
    same one (a --summarize elsewhere keeps the host that ran them), else this
    host."""
    hosts = {(r.get(k) or {}).get("host") for r in runs for k in ("load_before", "load_after")}
    return hosts.pop() if len(hosts) == 1 and None not in hosts else socket.gethostname()


def build_export(service: str, stamp: str, repeat: int, runs: list[dict], created: str | None = None,
                 any_load: bool = False, host_mode: str = "m4", max_load: float | None = None) -> dict:
    """The export of a stamp's saved runs, each judged again under this
    export's kind, host mode and --max-load (`judged`)."""
    kind = kind_of(service, any_load)
    threshold = guard.threshold_for(host_mode)
    runs = judged(runs, threshold, kind, max_load)
    accepted = [r for r in runs if r.get("accepted")]
    doc = {
        "schema": SCHEMA, "kind": kind, "service": service, "stamp": stamp, "repeat": repeat,
        "created": created or time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "host": runs_host(runs), "host_mode": host_mode, "max_load": max_load,
        # Copies: the export must never alias the bench's own definitions.
        "criterion": copy.deepcopy(CRITERION), "threshold": threshold.as_dict(),
        "utterances": dict(UTTERANCES),
        "local_page": dict(LOCAL_PAGE, reply_text=LOCAL_REPLY) if kind == "functional" else None,
        "note": note_of(kind, host_mode),
        "runs": sorted(accepted, key=lambda r: (list(UTTERANCES).index(r["utt"]), r["repeat"])),
        "rejected": [r for r in runs if not r.get("accepted")],
    }
    doc["summary"] = summarize(doc["runs"])
    return doc


def load_of(run: dict, key: str):
    """The 1-minute load average of a run's load record, or None."""
    load = (run.get(key) or {}).get("loadavg")
    return load[0] if isinstance(load, list) and load else None


def fmt(v, digits=2):
    return "–" if v is None else f"{v:.{digits}f}"


def pressure_cell(run: dict) -> str:
    """A run's memory pressure before and after, as the m1-mini markdown shows it."""
    return " / ".join(str((run.get(k) or {}).get("memory_pressure") or "–") for k in ("load_before", "load_after"))


def markdown(doc: dict) -> str:
    s = doc["summary"]
    everyday = doc.get("host_mode") == "m1-mini"
    mode_arg = " --host-mode m1-mini" if everyday else ""
    lines = [f"# Browser voice bench: {doc['service']} ({doc['kind']})", "",
             f"<!-- cspell:ignore {doc['stamp']} webaudio -->", "",
             f"Stamp `{doc['stamp']}`, {doc['repeat']} repeats per utterance, host {doc['host']}, "
             f"created {doc['created']}. Schema `{doc['schema']}`; check with "
             f"`python3 check_browser_results.py{mode_arg} results/<this file>.json`.", ""]
    if everyday:
        lines += [f"**{guard.EVERYDAY_LABEL}**", ""]
    lines += ["## Validity", ""]
    if doc["kind"] == "functional":
        lp = doc["local_page"]
        lines += [f"Functional run against the local test page (reply via `{lp['play']}` after "
                  f"{lp['silence_ms']} ms of silence and a {lp['reply_delay_ms']} ms delay). "
                  "**Not a latency measurement**: the page's reply time is its own constant. "
                  "No idle requirement applies; the load is recorded anyway.", ""]
    elif doc["kind"] == "diagnostic":
        lines += ["Diagnostic provider runs at whatever load the conductor host had (recorded per run). "
                  "**Not a latency measurement**: latency counts only from runs within guard.IdleThreshold "
                  "(README.md, \"Measurement validity\"); every run was signed in and isolated.", ""]
    elif everyday:
        lines += ["Measurement on m1-mini under its everyday load (`--host-mode m1-mini`, "
                  "guard.EverydayThreshold; Q15, decided 2026-11-16 by Zahary Karadjov): every accepted run "
                  "has m1-mini's 1-minute load and memory pressure recorded before and after it, beside the run "
                  "below, and no load limit applies. Every run was signed in and isolated.", ""]
        if doc.get("max_load") is not None:
            limit = doc["max_load"]
            limit = f"{limit:g}" if isinstance(limit, (int, float)) else str(limit)
            lines += [f"Load limit: each run started with m1-mini's 1-minute load at most {limit} "
                      "(`--max-load`; the operator's decision of 2026-11-17 by Zahary Karadjov, \"load at most "
                      "16\"). The load after a run is recorded, not limited.", ""]
    else:
        lines += ["Measurement: every accepted run had the conductor host within guard.IdleThreshold "
                  "before and after it.", ""]
    load = s["load_1min"]
    lines += [f"Conductor host 1-minute load over the accepted runs: {fmt(load[0])}–{fmt(load[1])}"
              if load else "No accepted runs.",
              "", "Every accepted run: the page's microphone was Chromium's fake device, and no "
              "process of the browser ran CoreAudio input or output.", "",
              "## End of speech → first audible reply", "",
              "| Utterance | Runs | Median (s) | Min (s) | Max (s) |",
              "| --- | --- | --- | --- | --- |"]
    for utt, u in s["utterances"].items():
        lines.append(f"| {utt} | {u['runs']} | {fmt(u['first_audible_median'])} | "
                     f"{fmt(u['first_audible_min'])} | {fmt(u['first_audible_max'])} |")
    lines += ["", "## Runs", "",
              "| Run | First audible (s) | Last audible (s) | Last mic audio (s) | Reply match | Load before | "
              "Load after | " + ("Memory pressure before / after | " if everyday else "") + "Transcript (assistant) |",
              "| --- | --- | --- | --- | --- | --- | --- | " + ("--- | " if everyday else "") + "--- |"]
    for r in doc["runs"]:
        fe = r["from_true_end"]
        m = r.get("reply_match")
        tr = (r.get("transcript") or {}).get("assistant") or "–"
        lines.append(f"| {r['name']} | {fmt(fe.get('reply_first_audible'))} | {fmt(fe.get('reply_last_audible'))} | "
                     f"{fmt(fe.get('input_last_audible'))} | {fmt(m['correlation'], 3) if m else '–'} | "
                     f"{fmt(load_of(r, 'load_before'))} | {fmt(load_of(r, 'load_after'))} | "
                     + (f"{pressure_cell(r)} | " if everyday else "") + f"{tr} |")
    lines += ["", f"Rejected attempts: {len(doc['rejected'])}.", ""]
    return "\n".join(lines)


def export(stem: Path, doc: dict) -> None:
    stem.parent.mkdir(parents=True, exist_ok=True)
    stem.with_suffix(".json").write_text(json.dumps(doc, indent=1, ensure_ascii=False) + "\n")
    stem.with_suffix(".md").write_text(markdown(doc))
    print(f"wrote {stem.with_suffix('.json')} and .md")


# --------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------

def bench(args, threshold) -> int:
    kind = kind_of(args.service, args.any_load)
    for utt in args.utts:
        for rep in range(1, args.repeat + 1):
            # Judged again under the current rules (`judged`), as the export will be.
            done = judged([r for r in load_runs(args.stamp, args.service) if r["utt"] == utt and r["repeat"] == rep],
                          threshold, kind, args.max_load)
            if any(r.get("accepted") for r in done):
                continue
            for attempt in range(len(done) + 1, len(done) + args.attempts + 1):
                if kind == "measurement":
                    try:
                        wait_until_idle(args, threshold)
                    except TimeoutError as e:
                        print(f"host not idle after {args.idle_wait:.0f} s: {e}", flush=True)
                        return 3
                run = run_once(args, utt, rep, attempt, threshold)
                fe = run.get("from_true_end") or {}
                print(f"  {run['name']} a{attempt}: {'accepted' if run['accepted'] else 'rejected'}; "
                      f"first audible {fe.get('reply_first_audible')} s; load "
                      f"{run['load_before'].get('loadavg', ['?'])[0]} -> {run['load_after'].get('loadavg', ['?'])[0]}"
                      + (f"; {'; '.join(run['rejected'])}" if run["rejected"] else ""), flush=True)
                if run["accepted"]:
                    break
                if kind == "functional":
                    return 1  # the load does not matter here, so a failure is a real one
            else:
                return 4
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--service", choices=SERVICES, required=True)
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--stamp", required=True, help="run-name prefix; with an existing one, runs are resumed")
    ap.add_argument("--utts", default=",".join(UTTERANCES), help="utterances (comma-separated; default all)")
    ap.add_argument("--export", type=Path, metavar="STEM", help="write STEM.json and STEM.md from the stamp's runs")
    ap.add_argument("--summarize", action="store_true", help="only write the export from the saved runs")
    ap.add_argument("--browser-profile", metavar="NAME",
                    help="a provider's managed Agent Browser Profile (the one `ah ask --browser-profile` uses)")
    ap.add_argument("--profile-dir", type=Path, help="a provider's logged-in Chromium profile (operator's choice)")
    ap.add_argument("--any-load", action="store_true",
                    help="provider: diagnostic runs at any conductor-host load (not a latency measurement)")
    ap.add_argument("--copy-profile", action="store_true", help="run each turn on a temporary copy of the profile")
    ap.add_argument("--headed", action="store_true", help="a visible browser window")
    ap.add_argument("--reply-timeout", type=float, default=60, help="seconds to wait for the reply")
    ap.add_argument("--idle-wait", type=float, default=900, help="measurement: seconds to wait for idle")
    ap.add_argument("--host-mode", choices=HOST_MODES, default="m4",
                    help="measurement: m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold: m1-mini's load and memory pressure recorded per run, no limit)")
    ap.add_argument("--max-load", type=float, metavar="L",
                    help="m1-mini mode: start a run only once the 1-minute load is at most L, and reject a run "
                         "recorded above it (the operator's decision of 2026-11-17)")
    ap.add_argument("--chrome", action="store_true",
                    help="provider: the installed Google Chrome, not Playwright's Chromium (the driver's --chrome)")
    ap.add_argument("--attempts", type=int, default=4)
    ap.add_argument("--keep-wav", action="store_true", help="keep the fed and captured WAVs of each run")
    args = ap.parse_args(argv)
    args.utts = [u for u in args.utts.split(",") if u]
    unknown = [u for u in args.utts if u not in UTTERANCES]
    if unknown:
        ap.error(f"unknown utterances {unknown}")
    if args.service != "local-test" and not (args.profile_dir or args.browser_profile) and not args.summarize:
        ap.error("--browser-profile or --profile-dir is required for a provider (the operator's signed-in profile)")
    if args.profile_dir and args.browser_profile:
        ap.error("--browser-profile and --profile-dir are exclusive")
    if args.any_load and args.service == "local-test":
        ap.error("--any-load is for provider runs (the local page never waits for idle)")
    if args.any_load and args.host_mode == "m1-mini":
        ap.error("--any-load does not apply with --host-mode m1-mini: that mode measures at any load, "
                 "with the load recorded per run")
    if args.max_load is not None and args.host_mode != "m1-mini":
        ap.error("--max-load applies with --host-mode m1-mini (the m4 mode has guard.IdleThreshold's load limit)")
    if args.max_load is not None and not args.max_load > 0:
        ap.error("--max-load must be a positive load")
    if args.chrome and args.service == "local-test":
        ap.error("--chrome is for provider runs (the local page keeps Playwright's defaults)")
    threshold = guard.threshold_for(args.host_mode)
    if not args.summarize:
        lock = None
        if kind_of(args.service, args.any_load) != "functional":
            try:
                lock = guard.BenchLock(BENCH_CACHE / "bench.lock", sys.argv).acquire()
            except guard.BenchBusy as e:
                print(f"refusing to start: {e}", file=sys.stderr, flush=True)
                return 2
        try:
            rc = bench(args, threshold)
        finally:
            if lock is not None:
                lock.release()
        if rc:
            return rc
    if args.export:
        export(args.export, build_export(args.service, args.stamp, args.repeat, load_runs(args.stamp, args.service),
                                         any_load=args.any_load, host_mode=args.host_mode,
                                         max_load=args.max_load))
    return 0


if __name__ == "__main__":
    sys.exit(main())
