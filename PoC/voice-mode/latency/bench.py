#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Latency bench for the conductor (../conductor): runs named presets of
file-mode conversations, each `--repeat N` times, keeps every run's JSON
latency report, and writes a markdown summary of medians and p90 per stage,
measured from the true end of speech.

    ./run.sh --list
    ./run.sh --preset baseline --repeat 5
    ./run.sh --preset baseline,partials,context --repeat 3 --brain none

Nothing is played aloud and no microphone is opened: utterances are
generated with `say -o` and fed by the conductor's file mode in real time.

Only runs on idle hosts count (guard.py, README.md "Measurement validity"):
one bench per host (a lock), no other client on the talker, the load of the
conductor host and the talker host under guard.IdleThreshold, and a talker
not still recovering from an earlier run's GPU out-of-memory. A run outside
it is rejected (kept under runs/rejected/) and run again. Resuming with
--stamp re-checks the runs already accepted against the current threshold.
"""

# cspell:ignore afconvert bargein nosmart nevermind utts loadavg getloadavg ncpu deepdml PYTHONUNBUFFERED

import argparse
import itertools
import json
import os
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import urlparse

import guard

HERE = Path(__file__).resolve().parent
CONDUCTOR = HERE.parent / "conductor"
CACHE = Path(os.environ.get("CONDUCTOR_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/conductor"))
BENCH_CACHE = Path(os.environ.get("LATENCY_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/latency"))

GPU_TALKER = "ws://gpu-server-002.home.arpa:8770"
GPU_STT = "http://gpu-server-002.home.arpa:8771"
STT_MODEL = "deepdml/faster-whisper-large-v3-turbo-ct2"
LOCAL_TALKER = "ws://127.0.0.1:8770"

UTTERANCES = {
    # name: list of (file stem, text); more than one file = a multi-turn case
    "smalltalk": [("smalltalk", "How are you doing today?")],
    "question": [("question", "Which branch is the platform repo on?")],
    "long": [("long", "I would like you to look at the conductor in the voice mode prototype, find the place "
                      "where the brain notes are scheduled, and tell me whether the grace period before a note "
                      "is spoken could be made shorter without talking over the user.")],
    "bargein": [("story", "Tell me a long story about a lighthouse keeper."),
                ("nevermind", "Never mind, tell me a joke please.")],
}

# Each preset: a base config, the variants (overrides) and the utterances.
# Config keys: path (gpu|local, or a cloud talker of guard.CLOUD_TALKERS: gemini), prefill, partials, ctx (tokens, in the
# instructions), ctx_update (tokens, a mid-session system item), vad, smart,
# brain (bool: ask the brain), early (bool: --brain-early).
BASE = {"path": "gpu", "prefill": "commit", "partials": 0.0, "ctx": 0, "ctx_update": 0, "vad": 0.2,
        "smart": True, "brain": False, "early": False}
PRESETS = {
    "baseline": {
        "about": "gpu talker, commit prefill, no partials, no context, VAD 0.2 s + Smart Turn, brain on",
        "variants": {"": {"brain": True}},
        "utts": ["smalltalk", "question", "long", "bargein"],
    },
    "vad": {
        "about": "VAD stop window 0.2/0.4 s, with and without Smart Turn",
        "variants": {f"vad{v}-{'smart' if s else 'nosmart'}": {"vad": v, "smart": s}
                     for v, s in itertools.product((0.2, 0.4), (True, False))},
        "utts": ["smalltalk", "question"],
    },
    "partials": {
        "about": "streaming STT partials every 0.5 / 1.0 s (0 = the baseline)",
        "variants": {f"p{p}": {"partials": p} for p in (0.0, 0.5, 1.0)},
        "utts": ["question", "long"],
    },
    "brain-early": {
        "about": "partials every 0.5 s, the stable partial goes to the brain early",
        "variants": {"late": {"partials": 0.5, "brain": True}, "early": {"partials": 0.5, "brain": True,
                                                                        "early": True}},
        "utts": ["question"],
    },
    "context": {
        "about": "screen context of ~0/500/2000/8000 tokens in the talker's instructions",
        "variants": {f"ctx{c}": {"ctx": c} for c in (0, 500, 2000, 8000)},
        "utts": ["question"],
    },
    "context-update": {
        "about": "screen context of ~500/2000/8000 tokens inserted mid-session as a system item",
        "variants": {f"upd{c}": {"ctx_update": c} for c in (500, 2000, 8000)},
        "utts": ["question"],
    },
    "incremental": {
        "about": "incremental prefill (talker support required), with and without partials",
        "needs": "incremental",
        "variants": {"commit": {"prefill": "commit"}, "incremental": {"prefill": "incremental"},
                     "incremental-p0.5": {"prefill": "incremental", "partials": 0.5}},
        "utts": ["smalltalk", "question", "long"],
    },
    "incremental-context": {
        "about": "incremental prefill with 2000/8000 tokens of screen context",
        "needs": "incremental",
        "variants": {f"{p}-ctx{c}": {"prefill": p, "ctx": c} for p in ("commit", "incremental") for c in (2000, 8000)},
        "utts": ["question"],
    },
    # The local talker (LFM2.5-Audio on MLX, ../talker) on the conductor host.
    # Three utterances, as the operator's Q-local decision of 2026-11-17 (by
    # Zahary Karadjov) asks: "3 utterances x 3 runs", each also in the gpu
    # exports, so the local row compares like with like. STT still goes to
    # --stt (gpu-server-002), whose load the run records as the talker host's.
    "local": {
        "about": "the talker on this Mac (skipped when nothing listens on :8770)",
        "variants": {"": {"path": "local"}},
        "utts": ["smalltalk", "question", "long"],
    },
    # VMP-M8: the cloud talker path. Runs only when named (never in `all`),
    # under ../keys/with-gemini-key, which puts the dev-credentials key in the
    # environment (../keys/README.md); the conductor reads it from there.
    "gemini": {
        "about": "Gemini Live through the conductor's GeminiTalker (a cloud talker: no talker host or client "
                 "count to record; the key from ../keys/with-gemini-key); runs only when named",
        "variants": {"": {"path": "gemini"}},
        "utts": ["smalltalk", "question", "long", "bargein"],
    },
}


def cloud_spec(cfg):
    """The conductor --talker spec of a cloud talker path (guard.CLOUD_TALKERS), else None."""
    return cfg["path"] if cfg["path"] in guard.CLOUD_TALKERS else None


def is_cloud_preset(name):
    """A preset whose runs go to a cloud talker: it needs an API key and spends its quota,
    so `--preset all` leaves it out."""
    return any(cloud_spec(dict(BASE, **over)) for over in PRESETS[name]["variants"].values())


def talker_of(cfg, args):
    """The conductor --talker of a run: the gpu or local talker's URL, or a cloud spec (gemini)."""
    return cloud_spec(cfg) or (args.gpu_talker if cfg["path"] == "gpu" else args.local_talker)


# A cloud talker refusing for quota or rate (Gemini's free tier: HTTP 429,
# RESOURCE_EXHAUSTED; https://ai.google.dev/gemini-api/docs/rate-limits) shows
# in the conductor's log as a failed connect ("talker gemini:...") or a
# "talker error:" line. The bench stops there instead of running the next case
# into the same refusal.
CLOUD_REFUSAL = re.compile(r"quota|RESOURCE_EXHAUSTED|\b429\b|rate.?limit", re.I)


def cloud_refusal(log_text):
    """The first talker failure line of a conductor log that is a quota or rate refusal, else None."""
    for line in log_text.splitlines():
        if ("talker error" in line or "talker gemini" in line) and CLOUD_REFUSAL.search(line):
            return line.strip()[:300]
    return None

# Stages in the summary, all in seconds from the true end of speech
# (barge_in_stop: from the true start of the interrupting speech).
STAGES = [
    ("vad_pause", "VAD pause"),
    ("turn_complete", "turn complete"),
    ("commit_sent", "commit sent"),
    ("talker_committed", "committed"),
    ("talker_response_created", "response.created"),
    ("talker_first_text", "first text"),
    ("talker_first_audible_audio", "first audible rx"),
    ("audible_playback", "audible playback"),
    ("stt_result", "STT final"),
    ("stt_partial_matched_final", "partial = final"),
    ("brain_sent", "brain sent"),
    ("brain_done", "brain done"),
    ("note_audible", "note audible"),
]
# The serial path from the end of speech to the first audible reply.
CHAIN = [
    ("true end → VAD pause", None, "vad_pause"),
    ("VAD pause → turn complete (Smart Turn)", "vad_pause", "turn_complete"),
    ("turn complete → commit sent", "turn_complete", "commit_sent"),
    ("commit sent → committed", "commit_sent", "talker_committed"),
    ("committed → response.created", "talker_committed", "talker_response_created"),
    ("response.created → first audible audio received", "talker_response_created", "talker_first_audible_audio"),
    ("received → audible in playback", "talker_first_audible_audio", "audible_playback"),
]


# --------------------------------------------------------------------------
# inputs
# --------------------------------------------------------------------------

def make_wav(path, text):
    """say -o (never plays anything) to AIFF, then afconvert to 16 kHz PCM16 WAV."""
    if path.exists():
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    aiff = path.with_suffix(".aiff")
    subprocess.run(["say", "-v", "Samantha", "-o", str(aiff), text], check=True)
    subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(aiff), str(path)], check=True)
    aiff.unlink()


def wavs(utt):
    return [BENCH_CACHE / "utts" / f"{stem}.wav" for stem, _ in UTTERANCES[utt]]


TERMINAL = """$ git status
On branch voice-mode
Your branch is ahead of 'origin/voice-mode' by 3 commits.
Changes not staged for commit:
  modified:   PoC/voice-mode/conductor/conductor.py
  modified:   PoC/voice-mode/talker/server.py
$ cargo build -p ah-cli
   Compiling ah-core v0.4.0 (/Users/zahary/ah/dev/agent-harbor/crates/ah-core)
   Compiling ah-rest-api v0.4.0 (/Users/zahary/ah/dev/agent-harbor/crates/ah-rest-api)
warning: unused variable: `session_id`
  --> crates/ah-rest-api/src/handlers/sessions.rs:214:13
    |
214 |         let session_id = req.session_id.clone();
    |             ^^^^^^^^^^ help: if this is intentional, prefix it with an underscore: `_session_id`
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 41.27s
$ just test-rust -p ah-core
running 212 tests
test workspace::tests::detects_git_worktree ... ok
test workspace::tests::lists_repositories ... ok
test snapshots::tests::zfs_snapshot_roundtrip ... ignored
test result: ok. 209 passed; 0 failed; 3 ignored; finished in 6.84s
$ git log --oneline -4
d23a84e80 poc(voice): talker README, run.sh, LFM turn hint, keep-warm and fast resampling
6bb708fff fix(voice-poc): talker container runs at nice -20 on the shared GPU host
51dee607d fix(voice-poc): talker streams faster than real time and cancels at once
df22ca1e0 wip(poc): talker fixes in progress (streaming speed, cancel)
"""


def screen_text(tokens):
    """~tokens of realistic screen text: an editor (code), a terminal and a file list.
    Tokens are estimated at 4 characters each."""
    if tokens <= 0:
        return ""
    budget = tokens * 4
    code = (CONDUCTOR / "talkers.py").read_text() + (CONDUCTOR / "conductor.py").read_text()
    try:
        files = subprocess.run(["git", "ls-files", "--full-name", ":/"], cwd=HERE, capture_output=True, text=True,
                               check=True).stdout
    except Exception:
        files = "\n".join(str(p.relative_to(HERE.parent)) for p in HERE.parent.rglob("*.py"))
    parts = [
        ("Editor: PoC/voice-mode/conductor/talkers.py", code, 0.5),
        ("Terminal (zsh)", TERMINAL * (1 + budget // len(TERMINAL)), 0.3),
        ("File explorer", files, 0.2),
    ]
    out = []
    for title, text, share in parts:
        n = int(budget * share)
        text = text * (1 + n // max(1, len(text)))
        out.append(f"=== {title} ===\n{text[:n]}")
    return "\n\n".join(out)


def context_file(tokens):
    path = BENCH_CACHE / "contexts" / f"screen-{tokens}.txt"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(screen_text(tokens))
    return path


# --------------------------------------------------------------------------
# environment
# --------------------------------------------------------------------------

def talker_up(url):
    """Something answers on the talker's port. This asks GET /health rather
    than opening a bare TCP connection: the talker logs every bare connection
    as a failed WebSocket handshake, with a traceback."""
    h = guard.talker_health(url)
    return "clients" in h or h.get("up", False)


def wait_for_talker(url, indent=""):
    """Wait (up to 30 min) for the talker to answer, so a talker redeploy pauses the bench."""
    waited = 0
    while not talker_up(url) and waited < 1800:
        if waited % 60 == 0:
            print(f"{indent}waiting for the talker at {url} ({waited}s)", flush=True)
        time.sleep(10)
        waited += 10
    return talker_up(url)


def wait_until_idle(args, talker, threshold):
    """Wait until guard.IdleThreshold says a run may start; returns the three
    snapshots it decided on. Raises HostsBusy after --idle-wait seconds. A
    cloud or browser talker (guard.REMOTE_TALKERS) has no host or health to
    read: guard.cloud_talker() stands for both. With `args.max_load` (a
    bench's --max-load, m1-mini mode) a run also waits until the conductor
    host's 1-minute load is at most that."""
    started = time.time()
    last_print = None
    remote = talker if talker in guard.REMOTE_TALKERS else None
    while True:
        host = guard.host_load()
        if remote:
            server = health = guard.cloud_talker(talker)
        else:
            server = guard.server_load(args.talker_ssh)
            health = guard.talker_health(talker)
        stop = threshold.stop_reasons(host)
        if stop:
            raise HostsBusy("; ".join(stop))
        reasons = threshold.ready_reasons(host, server, health, cloud=remote)
        max_load = getattr(args, "max_load", None)
        load = (host.get("loadavg") or [None])[0]
        if max_load is not None and isinstance(load, (int, float)) and load > max_load:
            reasons.append(f"conductor host load now {load:.2f} > --max-load {max_load:g}")
        if not reasons:
            return host, server, health
        waited = time.time() - started
        if waited > args.idle_wait:
            raise HostsBusy(f"not idle after {waited:.0f} s: {'; '.join(reasons)}")
        if last_print is None or time.time() - last_print >= 60:
            print(f"    waiting for idle ({waited:.0f}s): {'; '.join(reasons)}", flush=True)
            last_print = time.time()
        time.sleep(15)


class HostsBusy(RuntimeError):
    """The hosts did not become idle within --idle-wait."""


PROBE = r"""
import asyncio, json, sys
from talkers import RealtimeTalker
async def main():
    t = RealtimeTalker(sys.argv[1], instructions="probe", prefill=sys.argv[2])
    await t.connect()
    print(json.dumps({"x_prefill": t.prefill_echo, "model": t.session.get("model")}))
    await t.close()
asyncio.run(main())
"""


def probe_prefill(python, talker, mode):
    """The x_prefill the talker echoes in session.updated (None: unsupported)."""
    try:
        out = subprocess.run([python, "-c", PROBE, talker, mode], cwd=CONDUCTOR, capture_output=True, text=True,
                             timeout=30)
        return json.loads(out.stdout.strip().splitlines()[-1])
    except Exception as e:
        return {"error": str(e)}


# --------------------------------------------------------------------------
# runs
# --------------------------------------------------------------------------

def conductor_argv(cfg, utt, report, args):
    talker = talker_of(cfg, args)
    argv = ["conductor.py", "--talker", talker, "--stt", args.stt, "--stt-model", args.stt_model,
            "--report-json", str(report), "--output-wav", str(report.with_suffix(".wav")),
            "--talker-prefill", cfg["prefill"], "--vad-stop-secs", str(cfg["vad"]),
            "--max-wait", str(args.max_wait)]
    for wav in wavs(utt):
        argv += ["--input-wav", str(wav)]
    if utt == "bargein":
        argv += ["--barge-in-after", "2"]
    if not cfg["smart"]:
        argv.append("--no-smart-turn")
    if cfg["partials"]:
        argv += ["--stt-partials", str(cfg["partials"])]
    if cfg["early"]:
        argv.append("--brain-early")
    if cfg["ctx"]:
        argv += ["--context-file", str(context_file(cfg["ctx"]))]
    if cfg["ctx_update"]:
        argv += ["--context-update", str(context_file(cfg["ctx_update"])), "--context-update-at", "0"]
    argv += ["--brain", args.brain if cfg["brain"] and args.brain != "none" else "none"]
    return argv


def run_one(python, name, cfg, utt, k, args, env, ready=None, threshold=None):
    """One conductor run. `ready` holds the (host, server, talker health)
    snapshots taken just before it; the result records them, the snapshots
    after it, and (with `threshold`) whether the run counts."""
    out_dir = args.out / "runs"
    out_dir.mkdir(parents=True, exist_ok=True)
    report = out_dir / f"{name}.json"
    log = out_dir / f"{name}.log"
    argv = conductor_argv(cfg, utt, report, args)
    before, server_before, health_before = ready or (guard.host_load(), None, None)
    started = time.time()
    with open(log, "w") as f:
        try:
            rc = subprocess.run([python, *argv], cwd=CONDUCTOR, stdout=f, stderr=subprocess.STDOUT, env=env,
                                timeout=args.max_wait + 180).returncode
        except subprocess.TimeoutExpired:
            rc = "timeout"
    result = {"name": name, "config": cfg, "utt": utt, "repeat": k, "rc": rc, "wall": time.time() - started,
              "load_before": before, "load_after": guard.host_load(), "log": str(log),
              "server_before": server_before, "talker_health_before": health_before}
    if guard.is_cloud(server_before):
        result["server_after"] = guard.cloud_talker(server_before["cloud"])
    elif server_before is not None:
        result["server_after"] = guard.server_load(args.talker_ssh)
    wav = report.with_suffix(".wav")
    if wav.exists() and not args.keep_wav:
        wav.unlink()  # the report holds every measurement; the recording is ~1.5 MB a run
    data = json.loads(report.read_text()) if report.exists() else {"utterances": []}
    result["talker_recovery"] = guard.talker_recovery(data)
    if threshold is not None:
        result["threshold"] = threshold.as_dict()
        result["rejected"] = threshold.run_reasons(result, data.get("meta"))
        result["accepted"] = not result["rejected"]
    data["bench"] = result
    report.write_text(json.dumps(data, indent=1, default=str))
    return report


# --------------------------------------------------------------------------
# summary
# --------------------------------------------------------------------------

def pct(values, q):
    values = sorted(values)
    if not values:
        return None
    if len(values) == 1:
        return values[0]
    pos = (len(values) - 1) * q
    lo = int(pos)
    hi = min(lo + 1, len(values) - 1)
    return values[lo] + (values[hi] - values[lo]) * (pos - lo)


def fmt(v):
    return "–" if v is None else f"{v:.2f}"


def cell(values):
    if not values:
        return "–"
    return f"{fmt(statistics.median(values))} / {fmt(pct(values, 0.9))}"


REPLY_STAGES = {
    "talker_response_created": "talker_response_created",
    "talker_first_text": "talker_first_text",
    "talker_first_audio_chunk": "talker_first_audio_chunk",
    "talker_first_audible_audio": "talker_first_audible_audio",
    "playback_start": "playback_start",
    "audible_playback": "talker_audible_playback",
    "talker_response_done": "talker_response_done",
}


def reply_to_last_turn(report, u):
    """Recompute the reply stages from the event log for the reply to the utterance's last VAD turn.

    When Smart Turn splits an utterance at a pause, the talker may answer the first part before the
    user has finished; that reply is not the answer to the utterance."""
    if not u.get("vad_turns") or not u.get("true_speech_end"):
        return
    last = u["vad_turns"][-1]
    by_resp = {}
    for e in report.get("events", []):
        if e.get("turn") == last and e.get("response_id") and e.get("kind", "reply") == "reply":
            by_resp.setdefault(e["response_id"], {}).setdefault(e["stage"], e["t"])
    if not by_resp:
        return
    # the first reply to that turn that became audible, else the first one
    rid = next((r for r, st in by_resp.items() if "talker_audible_playback" in st), next(iter(by_resp)))
    st = by_resp[rid]
    for key, stage in REPLY_STAGES.items():
        for rel, origin in (("from_true_end", u["true_speech_end"]), ("from_true_start", u.get("true_speech_start"))):
            if stage in st and origin:
                u.setdefault(rel, {})[key] = round(st[stage] - origin, 4)
            elif key in u.get(rel, {}):
                del u[rel][key]


def load_reports(out):
    reports = []
    for path in sorted((out / "runs").glob("*.json")):
        try:
            r = json.loads(path.read_text())
        except json.JSONDecodeError:
            continue
        for u in r.get("utterances", []):
            reply_to_last_turn(r, u)
        reports.append(r)
    return reports


def group_key(r):
    b = r["bench"]
    return b["preset"], b["variant"], b["utt"]


def counted(r, stamp=None):
    """A run the summary uses: from this bench session (`stamp`) and, when the
    bench judged it (guard.IdleThreshold), accepted. Runs from before the
    guard existed carry no verdict and are kept."""
    b = r.get("bench", {})
    if "preset" not in b:
        return False
    if stamp and not b.get("name", "").startswith(f"{stamp}-"):
        return False
    return b.get("accepted", True)


def chain_steps(us):
    """Median seconds of each CHAIN step over the utterance reports `us`, and their sum."""
    steps = []
    for _, a, b in CHAIN:
        vals = [u["from_true_end"][b] - (u["from_true_end"][a] if a else 0.0) for u in us
                if b in u.get("from_true_end", {}) and (a is None or a in u["from_true_end"])]
        steps.append(statistics.median(vals) if vals else None)
    return steps, sum(s for s in steps if s is not None)


def summarize(out, max_load=None, name="summary.md", stamp=None):
    reports = [r for r in load_reports(out) if counted(r, stamp)]
    skipped = 0
    if max_load is not None:
        kept = [r for r in reports if (r["bench"].get("load_before") or {}).get("loadavg", [0])[0] <= max_load]
        skipped = len(reports) - len(kept)
        reports = kept
    groups = {}
    for r in reports:
        groups.setdefault(group_key(r), []).append(r)
    lines = ["# Latency bench summary", "", "<!-- cspell:ignore bargein nosmart -->", "",
             f"{len(reports)} runs. Cells: median / p90 in seconds from the **true end of speech** of the "
             "utterance (barge-in: from the true start of the interrupting speech). n = runs with that stage."
             + (f" Runs started at a 1-min load average above {max_load:g} are left out ({skipped})."
                if max_load is not None else ""), ""]
    loads = [r["bench"]["load_before"]["loadavg"][0] for r in reports if r["bench"].get("load_before")]
    mem = [r["bench"]["load_before"].get("memory_free_pct") for r in reports if r["bench"].get("load_before")]
    mem = [m for m in mem if m is not None]
    if loads:
        lines.append(f"Mac load average (1 min) before runs: median {statistics.median(loads):.1f}, "
                     f"range {min(loads):.1f}–{max(loads):.1f} on {os.cpu_count()} cores"
                     + (f"; memory free {min(mem)}–{max(mem)} %" if mem else "") + ".")
        lines.append("")

    by_preset = {}
    for key in sorted(groups):
        by_preset.setdefault(key[0], []).append(key)
    for preset, keys in by_preset.items():
        lines += [f"## {preset}", "", PRESETS.get(preset, {}).get("about", ""), ""]
        header = (["variant", "utterance", "n", "talker x_prefill", "Mac feed lag"]
                  + [label for _, label in STAGES])
        lines.append("| " + " | ".join(header) + " |")
        lines.append("|" + "---|" * len(header))
        for key in keys:
            rs = groups[key]
            us = [u for r in rs for u in r.get("utterances", [])[-1:]]  # the last utterance of each run
            echo = sorted({str(r["meta"].get("prefill_echo")) for r in rs if r.get("meta")})
            lag = [r["meta"]["feed_lag_max"] for r in rs if r.get("meta", {}).get("feed_lag_max") is not None]
            row = [key[1] or "–", key[2], str(len(us)), ",".join(echo), cell(lag)]
            for stage, _ in STAGES:
                row.append(cell([u["from_true_end"][stage] for u in us if stage in u.get("from_true_end", {})]))
            lines.append("| " + " | ".join(row) + " |")
        lines.append("")
        # The serial chain to the first audible reply, median per step, with shares.
        lines += ["Path from the end of speech to the first audible reply (median s, share of the total):", ""]
        header = ["variant", "utterance"] + [c[0] for c in CHAIN] + ["total"]
        lines.append("| " + " | ".join(header) + " |")
        lines.append("|" + "---|" * len(header))
        for key in keys:
            us = [u for r in groups[key] for u in r.get("utterances", [])[-1:]]
            steps, total = chain_steps(us)
            row = [key[1] or "–", key[2]]
            row += [f"{s:.2f} ({s / total * 100:.0f}%)" if s is not None and total > 0 else "–" for s in steps]
            row.append(f"{total:.2f}")
            lines.append("| " + " | ".join(row) + " |")
        lines.append("")
        # Barge-in, partials and talker timing, where present.
        extra = []
        for key in keys:
            us_all = [u for r in groups[key] for u in r.get("utterances", [])]
            barge = [u["from_true_start"]["barge_in_stop"] for u in us_all
                     if "barge_in_stop" in u.get("from_true_start", {})]
            if barge:
                extra.append(f"- {key[1] or preset} / {key[2]}: the talker stops {cell(barge)} s after the user "
                             "starts speaking over it")
            partials = [p for r in groups[key] for u in r.get("utterances", [])[-1:] for p in u.get("partials", [])]
            if partials:
                lat = [p["secs"] for p in partials if p.get("secs") is not None]
                extra.append(f"- {key[1] or preset} / {key[2]}: {len(partials)} partials, latency {cell(lat)} s")
            timing = {}
            for r in groups[key]:
                for u in r.get("utterances", []):
                    for e in u.get("talker_timing", []):
                        if isinstance(e.get("secs"), (int, float)):
                            timing.setdefault(e.get("timing"), []).append(e["secs"])
            if timing:
                extra.append(f"- {key[1] or preset} / {key[2]}: talker timing (median / p90 s, count): "
                             + "; ".join(f"{k} {cell(v)} ({len(v)})" for k, v in sorted(timing.items())))
            ctx_upd = [c.get("item_created", 0) - c["sent"] for r in groups[key]
                       for c in r.get("context_updates", []) if c.get("item_created")]
            if ctx_upd:
                extra.append(f"- {key[1] or preset} / {key[2]}: screen update item.create → item.created "
                             f"{cell(ctx_upd)} s")
            failed = [e.get("details") for r in groups[key] for e in r.get("events", [])
                      if e["stage"] == "talker_response_failed"]
            if failed:
                why = sorted({(d or {}).get("error", {}).get("message", "?")[:40] for d in failed})
                extra.append(f"- {key[1] or preset} / {key[2]}: the talker failed {len(failed)} response(s) "
                             f"({'; '.join(why)}…)")
            fails = [r["bench"] for r in groups[key] if r["bench"].get("rc") not in (0, None)]
            if fails:
                extra.append(f"- {key[1] or preset} / {key[2]}: {len(fails)} run(s) failed (rc "
                             f"{', '.join(str(f['rc']) for f in fails)}; see the logs)")
        if extra:
            lines += extra + [""]
    text = "\n".join(lines) + "\n"
    out.mkdir(parents=True, exist_ok=True)
    (out / name).write_text(text)
    return text


# --------------------------------------------------------------------------
# results for the repository
# --------------------------------------------------------------------------

RESULTS_SCHEMA = "voice-poc.latency.results.v1"


def compact_run(r):
    """What the repository keeps of one run: identity, verdict, the load of
    both hosts, and the stages of its last utterance from the true end of speech."""
    b = r["bench"]
    meta = r.get("meta") or {}
    u = (r.get("utterances") or [{}])[-1]
    timing = {}
    for e in u.get("talker_timing", []):
        if isinstance(e.get("secs"), (int, float)):
            timing.setdefault(e.get("timing"), []).append(e["secs"])
    return {
        "name": b["name"], "preset": b.get("preset"), "variant": b.get("variant"), "utt": b.get("utt"),
        "repeat": b.get("repeat"), "attempt": b.get("attempt"), "rc": b.get("rc"), "wall": round(b["wall"], 2),
        "accepted": b.get("accepted"), "rejected": b.get("rejected"), "config": b.get("config"),
        "load_before": b.get("load_before"), "load_after": b.get("load_after"),
        "server_before": b.get("server_before"), "server_after": b.get("server_after"),
        "talker_health_before": b.get("talker_health_before"), "talker": meta.get("talker"),
        "talker_clients_max": meta.get("talker_clients_max"), "feed_lag_max": meta.get("feed_lag_max"),
        "prefill_echo": meta.get("prefill_echo"),
        "from_true_end": u.get("from_true_end", {}),
        "from_true_start": {k: v for k, v in u.get("from_true_start", {}).items() if k == "barge_in_stop"},
        "split": u.get("split"), "transcript": u.get("transcript"), "reply_text": u.get("reply_text"),
        "talker_timing": timing,
        "partial_secs": [p["secs"] for p in u.get("partials", []) if p.get("secs") is not None],
        "talker_failed": [((e.get("details") or {}).get("error") or {}).get("message", "?")[:80]
                          for e in r.get("events", []) if e.get("stage") == "talker_response_failed"],
        # From the whole run's event log (talker_timing above is the measured
        # utterance's only), so a recovery in an earlier turn is not lost.
        "talker_recovery": guard.talker_recovery(r),
    }


def dump_results(doc):
    """The export's JSON with one run per line: a fraction of the indented size,
    and a rerun of one case shows as a one-line diff."""
    def one(v):
        return json.dumps(v, ensure_ascii=False, default=str, separators=(",", ":"))
    parts = []
    for key, value in doc.items():
        if isinstance(value, list) and value and isinstance(value[0], dict):
            body = ",\n".join("  " + one(x) for x in value)
            parts.append(f"{one(key)}: [\n{body}\n ]")
        elif isinstance(value, dict) and value and all(isinstance(v, dict) for v in value.values()):
            body = ",\n".join(f"  {one(k)}: {one(v)}" for k, v in value.items())
            parts.append(f"{one(key)}: {{\n{body}\n }}")
        else:
            parts.append(f"{one(key)}: {one(value)}")
    return "{\n " + ",\n ".join(parts) + "\n}\n"


def _range(values, digits=2):
    values = [v for v in values if isinstance(v, (int, float))]
    if not values:
        return "–"
    return f"{statistics.median(values):.{digits}f} ({min(values):.{digits}f}–{max(values):.{digits}f})"


def talker_deploy(health):
    """The talker deploy a run used, from its GET /health before the run
    (start time, sources, settings), as a short stable key; None when the
    talker did not say (a talker older than VMP-M3)."""
    if not isinstance(health, dict) or "started" not in health:
        return None
    return json.dumps({k: health.get(k) for k in ("started", "sources", "settings")}, sort_keys=True)


# m1-mini mode (Q2, decided 2026-11-07 by Zahary Karadjov): gpu-server-002's
# 1-minute load is recorded per run beside m1-mini's, with no limit.
PER_RUN_LOAD_HEADING = "## Load per run"
EVERYDAY_SERVER_RULE = "decided 2026-11-07 by Zahary Karadjov"


def per_run_load_table(benches: list[dict]) -> list[str]:
    """The markdown "Load per run" section: for every accepted run, both
    hosts' 1-minute load average before and after and m1-mini's memory
    pressure (everyday-use figures; check_results.py looks for each run)."""
    def first(snap):
        load = (snap or {}).get("loadavg")
        return fmt(load[0]) if isinstance(load, list) and load else "–"

    lines = [PER_RUN_LOAD_HEADING, "",
             "Each accepted run's 1-minute load average, the conductor host's beside the talker host's "
             "(gpu-server-002, no limit in this mode; – for a cloud talker, which has no host of ours):", "",
             "| run | conductor load before | after | memory pressure before / after | talker host load before "
             "| after |", "|---|---|---|---|---|---|"]
    for b in sorted(benches, key=lambda b: ((b.get("load_before") or {}).get("at") or 0, b.get("name") or "")):
        lines.append("| " + " | ".join([
            str(b.get("name")), first(b.get("load_before")), first(b.get("load_after")),
            f"{(b.get('load_before') or {}).get('memory_pressure')} / {(b.get('load_after') or {}).get('memory_pressure')}",
            first(b.get("server_before")), first(b.get("server_after"))]) + " |")
    return lines


def export(out, stamp, stem, threshold, excluded=None, why=None):
    """Write <stem>.json (every accepted and rejected run of `stamp`, compact,
    plus the per-stage breakdown) and <stem>.md (load and validity, then the
    summary tables) for latency/results/. check_results.py validates both.
    `excluded`: the (preset, variant, utterance) cases left out of the
    session on purpose, with `why`; recorded in both files."""
    stem = Path(stem)
    stem.parent.mkdir(parents=True, exist_ok=True)
    accepted = [r for r in load_reports(out) if counted(r, stamp)]
    rejected = []
    for path in sorted((out / "runs" / "rejected").glob(f"{stamp}-*.json")):
        try:
            r = json.loads(path.read_text())
        except json.JSONDecodeError:
            continue
        rejected.append(r)
    groups = {}
    for r in accepted:
        groups.setdefault(group_key(r), []).append(r)
    breakdown = {}
    for key, rs in sorted(groups.items()):
        us = [u for r in rs for u in r.get("utterances", [])[-1:]]
        steps, total = chain_steps(us)
        audible = [u["from_true_end"]["audible_playback"] for u in us
                   if "audible_playback" in u.get("from_true_end", {})]
        breakdown["/".join(k or "base" for k in key)] = {
            "n": len(rs), "n_audible": len(audible),
            "end_to_audible_median": round(statistics.median(audible), 4) if audible else None,
            "steps": {label: (round(v, 4) if v is not None else None) for (label, _, _), v in zip(CHAIN, steps)},
            "steps_total": round(total, 4),
        }
    first = accepted[0]["bench"] if accepted else {}
    # A local-talker session (every accepted run on the `local` path): the
    # talker runs on the conductor host, and the host whose load the runs
    # record as the talker host's (--talker-ssh) serves only STT.
    local = bool(accepted) and all((r["bench"].get("config") or {}).get("path") == "local" for r in accepted)
    server_host = (first.get("server_before") or {}).get("host")
    doc = {
        "schema": RESULTS_SCHEMA, "stamp": stamp, "generated": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "conductor_host": (first.get("load_before") or {}).get("host"),
        "talker_host": (first.get("load_before") or {}).get("host") if local else server_host,
        **({"talker_path": "local", "stt_host": server_host} if local else {}),
        "threshold": threshold.as_dict(), "chain": [label for label, _, _ in CHAIN],
        "host_mode": host_mode_of(threshold),
        "excluded": {"cases": ["/".join(k or "base" for k in c) for c in excluded or []], "why": why}
        if excluded else None,
        "runs": [compact_run(r) for r in accepted], "rejected": [compact_run(r) for r in rejected],
        "breakdown": breakdown,
    }
    js = stem.with_suffix(".json")
    js.write_text(dump_results(doc))

    t = threshold
    everyday = isinstance(t, guard.EverydayThreshold)
    title = (f"{doc['conductor_host']} conductor, local talker on {doc['talker_host']}, STT on {doc['stt_host']}"
             if local else f"{doc['conductor_host']} conductor, {doc['talker_host']} talker")
    lines = [f"# Latency bench: {title}", "",
             "<!-- cspell:ignore bargein nosmart minicpm -->", "",
             f"Bench session `{stamp}`, exported {doc['generated']}. Every run, accepted or rejected, with the "
             f"load of both hosts: [{js.name}]({js.name}) (validated by `check_results.py`"
             f"{' --host-mode m1-mini' if everyday else ''}).", ""]
    if everyday:
        lines += [f"**{guard.EVERYDAY_LABEL}**", ""]
    lines += ["## Measurement validity", "",
             "A run counts only when (`guard.IdleThreshold`, README.md \"Measurement validity\"):", "",
             (f"- conductor host ({t.host}, everyday mode, `guard.EverydayThreshold`): its load average, memory "
              "pressure and feed lag are recorded before and after every run, and no limit applies to them; a run "
              "is discarded only when it fails outright;" if everyday else
              f"- conductor host: 1-min load average ≤ {t.load_fraction:g} × logical CPUs before and after the "
              f"run, memory pressure {t.memory_pressure} before and after, conductor feed lag ≤ {t.feed_lag_max:g} s;"),
             (f"- talker host: 1-min load average ≤ {t.server_load_fraction:g} × CPUs before and after, every GPU "
              f"≤ {t.gpu_util_max} % busy before the run;" if t.server_load_fraction is not None else
              f"- talker host: its 1-min load average is recorded before and after every run, with no limit "
              f"({EVERYDAY_SERVER_RULE}; \"{PER_RUN_LOAD_HEADING[3:]}\" below), and every GPU ≤ {t.gpu_util_max} % "
              "busy before the run;"),
             f"- talker: no client before the run, at most {t.max_talker_clients} (the conductor) during it.", "",
             "- talker: not still recovering from an earlier run's GPU out-of-memory (no `oom_recovery` or "
             "`replay` during the run, unless one of the run's own replies ran out of memory).", "",
             f"{len(accepted)} accepted runs, {len(rejected)} rejected attempts (run again).", ""]
    clouds = sorted({r["bench"]["server_before"]["cloud"] for r in accepted
                     if guard.is_cloud(r["bench"].get("server_before"))})
    if clouds:
        lines += [f"Cloud talker ({', '.join(clouds)}): the talker-host, GPU and client conditions above do not "
                  "apply to its runs; it has no host of ours and reports no client count (`guard.CLOUD_TALKERS`). "
                  "Its protocol has no commit acknowledgement, so \"commit sent → committed\" and \"committed → "
                  "response.created\" are empty below and the wait between them is outside the steps' sum: "
                  "end → audible is the measure.", ""]
    if local:
        lines += [f"Local talker: the talker runs on the conductor host ({doc['talker_host']}), whose load is the "
                  "conductor host's above. The \"talker host\" columns below are the STT host's "
                  f"({doc['stt_host']}, `--stt`), which the conductor still uses; its GPU-idle condition applies "
                  "to it, and the talker's client count is the local talker's own (GET /health).", ""]
    oom = [r for r in accepted if guard.talker_recovery(r)["oom_failures"]]
    if oom:
        answered = sum(1 for r in oom if "audible_playback" in ((r.get("utterances") or [{}])[-1]
                                                              .get("from_true_end") or {}))
        cases = sorted({"/".join(k or "base" for k in group_key(r)) for r in oom})
        lines += [f"Out of GPU memory (a finding, not a rejection): in {len(oom)} accepted runs a talker reply "
                  f"failed with CUDA OOM, and {answered} of them still answered audibly ({', '.join(cases)}). "
                  "The runs after them that found the talker recovering were rejected and run again.", ""]
    reasons = {}
    for r in rejected:
        # Not `why`: that is the exclusion reason, written below.
        for reason in r["bench"].get("rejected") or []:
            kind = re.sub(r"[0-9.]+", "N", reason)  # "conductor host load before N > N"
            reasons[kind] = reasons.get(kind, 0) + 1
    if reasons:
        lines += ["Rejections by reason (a rejected attempt can have several):", ""]
        lines += [f"- {k}: {v}" for k, v in sorted(reasons.items(), key=lambda kv: -kv[1])] + [""]
    if excluded:
        lines += [f"Cases left out of this session ({len(excluded)}): "
                  + ", ".join("/".join(k or "base" for k in c) for c in excluded) + f". Why: {why}", ""]
    deploys = {}
    for r in accepted:
        health = r["bench"].get("talker_health_before")
        key = (json.dumps({"cloud": health["cloud"], "talker": (r.get("meta") or {}).get("talker")})
               if guard.is_cloud(health) else talker_deploy(health))
        deploys.setdefault(key, []).append(r)
    lines += ["Talker deploys the accepted runs used (GET /health before each run):", ""]
    for key, rs in deploys.items():
        if key is not None and "cloud" in json.loads(key):
            d = json.loads(key)
            lines.append(f"- cloud talker {d['cloud']} ({d['talker']}; no /health, no talker host): {len(rs)} runs")
            continue
        if key is None:
            lines.append(f"- not reported (a talker older than VMP-M3): {len(rs)} runs")
            continue
        d = json.loads(key)
        lines.append(f"- started {d['started']}, sources {d['sources']}, settings {json.dumps(d['settings'])}: "
                     f"{len(rs)} runs")
    lines += [""]
    lines += ["Load of the accepted runs, median (range):", "",
              "| preset | runs | conductor load before | after | memory pressure | memory free % | talker host load before | after | GPU 0 / 1 util before % | talker clients | feed lag s |",
              "|---|---|---|---|---|---|---|---|---|---|---|"]
    by_preset = {}
    for r in accepted:
        by_preset.setdefault(r["bench"]["preset"], []).append(r["bench"] | {"meta": r.get("meta") or {}})
    for preset, bs in sorted(by_preset.items()):
        def lb(b, k):
            return (b.get(k) or {}).get("loadavg", [None])[0]
        gpu = [g["util_pct"] for b in bs for g in (b.get("server_before") or {}).get("gpus", [])]
        pressures = sorted({(b.get(k) or {}).get("memory_pressure") for b in bs for k in ("load_before", "load_after")})
        lines.append("| " + " | ".join([
            preset, str(len(bs)), _range([lb(b, "load_before") for b in bs]), _range([lb(b, "load_after") for b in bs]),
            ", ".join(str(x) for x in pressures),
            _range([(b.get("load_before") or {}).get("memory_free_pct") for b in bs], 0),
            _range([lb(b, "server_before") for b in bs]), _range([lb(b, "server_after") for b in bs]),
            _range(gpu, 0),
            ", ".join(str(x) for x in sorted({b["meta"].get("talker_clients_max") for b in bs}, key=str)),
            _range([b["meta"].get("feed_lag_max") for b in bs], 3)]) + " |")
    if everyday:
        lines += [""] + per_run_load_table([r["bench"] for r in accepted])
    lines += ["", "## End of speech → first audible reply, per stage", "",
              "Median seconds of each step from the **true end of speech**, over the accepted runs "
              "(n = runs with an audible reply):", "",
              "| preset / variant / utterance | n | " + " | ".join(doc["chain"]) + " | sum | end → audible (median) |",
              "|" + "---|" * (len(doc["chain"]) + 4)]
    for key, bd in breakdown.items():
        lines.append("| " + " | ".join([key, f"{bd['n_audible']}/{bd['n']}"]
                                       + [fmt(v) for v in bd["steps"].values()]
                                       + [fmt(bd["steps_total"] if bd["n_audible"] else None),
                                          fmt(bd["end_to_audible_median"])]) + " |")
    lines += [""]
    body = summarize(out, stamp=stamp, name=f"summary-{stamp}.md").split("\n")
    # summarize()'s own title and cspell line are replaced by the ones above
    start = next(i for i, ln in enumerate(body) if ln.startswith("## "))
    lines += ["## Per preset (median / p90)", ""]
    lines += [ln.replace("## ", "### ", 1) if ln.startswith("## ") else ln for ln in body[start:]]
    md = stem.with_suffix(".md")
    md.write_text("\n".join(lines).rstrip() + "\n")
    return md, js


# --------------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--preset", default="baseline", help="comma-separated preset names, or all (default baseline)")
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--utts", help="only these utterances (comma-separated)")
    ap.add_argument("--variants", help="only these variants (comma-separated)")
    ap.add_argument("--exclude-variants", help="leave these variants out (comma-separated); the export records "
                                               "them with --exclude-why")
    ap.add_argument("--exclude-why", help="why --exclude-variants leaves them out (recorded in the export)")
    ap.add_argument("--brain", default="http://127.0.0.1:8787", help="brain URL for presets that use it, or none")
    ap.add_argument("--gpu-talker", default=GPU_TALKER)
    ap.add_argument("--local-talker", default=LOCAL_TALKER)
    ap.add_argument("--stt", default=GPU_STT)
    ap.add_argument("--stt-model", default=STT_MODEL)
    ap.add_argument("--max-wait", type=float, default=60, help="conductor --max-wait (default %(default)s)")
    ap.add_argument("--idle-wait", type=float, default=900,
                    help="seconds to wait for idle hosts before a run; then the bench stops with exit 3 "
                         "(resume with --stamp). Default %(default)s")
    ap.add_argument("--load-fraction", type=float,
                    help="conductor host: the most 1-min load average a run may start and end at, as a fraction of "
                         "its logical CPUs (default guard.IdleThreshold's); recorded with every run and the export")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="how the conductor host is judged: m4 (idle host, guard.IdleThreshold; the default) or "
                         "m1-mini (everyday load, guard.EverydayThreshold: load and memory pressure recorded, no "
                         "limit; only runs that fail outright are discarded; the bench stops if memory pressure "
                         "turns critical)")
    ap.add_argument("--attempts", type=int, default=4, help="runs of each case until one is accepted "
                                                            "(default %(default)s)")
    ap.add_argument("--talker-ssh", help="ssh host of the gpu talker, for its load (default: the talker URL's host)")
    ap.add_argument("--keep-wav", action="store_true", help="keep each run's stereo recording (about 1.5 MB)")
    ap.add_argument("--export", metavar="STEM", help="also write STEM.md and STEM.json for latency/results/ "
                                                    "(with --summarize: from --stamp's runs)")
    ap.add_argument("--stamp", help="run-name prefix; with an existing one, runs already accepted are "
                                    "skipped (resume after an interruption or a BLOCKED stop)")
    ap.add_argument("--out", type=Path, default=BENCH_CACHE / "results", help="results directory")
    ap.add_argument("--python", default=str(CACHE / "venv/bin/python"), help="the conductor's venv Python")
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--dry-run", action="store_true", help="print the conductor command lines only")
    ap.add_argument("--summarize", action="store_true", help="only rewrite summary.md from the run JSONs")
    ap.add_argument("--summary-max-load", type=float,
                    help="summary: leave out runs started above this 1-min load average")
    args = ap.parse_args()

    if args.list:
        for name, p in PRESETS.items():
            print(f"{name:20s} {p['about']}\n{'':20s} variants: {', '.join(v or '-' for v in p['variants'])}; "
                  f"utterances: {', '.join(p['utts'])}")
        return
    args.talker_ssh = args.talker_ssh or urlparse(args.gpu_talker).hostname
    if args.summarize:
        print(summarize(args.out, args.summary_max_load,
                        "summary.md" if args.summary_max_load is None else f"summary-load{args.summary_max_load:g}.md",
                        stamp=args.stamp))
        if args.export:
            if not args.stamp:
                raise SystemExit("--summarize --export needs --stamp")
            print("exported", *export(args.out, args.stamp, args.export, threshold_of(args),
                                      excluded_cases(args, names_of(args)), args.exclude_why))
        return 0
    if args.dry_run:
        return dry_run(args, names_of(args))
    try:
        lock = guard.BenchLock(BENCH_CACHE / "bench.lock", sys.argv).acquire()
    except guard.BenchBusy as e:
        print(f"refusing to start: {e}", file=sys.stderr, flush=True)
        return 2
    try:
        return bench(args, names_of(args))
    finally:
        lock.release()


def threshold_of(args):
    """guard.IdleThreshold, with --load-fraction when given; guard.EverydayThreshold
    with --host-mode m1-mini (which takes no load fraction)."""
    mode = getattr(args, "host_mode", None) or "m4"
    if mode != "m4":
        if getattr(args, "load_fraction", None) is not None:
            raise SystemExit(f"--load-fraction does not apply with --host-mode {mode}: no load limit applies there")
        return guard.threshold_for(mode)
    if getattr(args, "load_fraction", None) is None:
        return guard.IdleThreshold()
    return guard.IdleThreshold(load_fraction=args.load_fraction)


def host_mode_of(threshold) -> str:
    """The --host-mode a threshold belongs to (recorded in the export)."""
    return "m1-mini" if isinstance(threshold, guard.EverydayThreshold) else "m4"


def wanted(args, variant):
    """--variants keeps only the named variants, --exclude-variants drops the named ones."""
    if args.variants and variant not in args.variants.split(","):
        return False
    return not (args.exclude_variants and variant in args.exclude_variants.split(","))


def excluded_cases(args, names):
    """(preset, variant, utterance) of every case --exclude-variants leaves out."""
    if not args.exclude_variants:
        return []
    drop = set(args.exclude_variants.split(","))
    return [(n, v, u) for n in names for v in PRESETS[n]["variants"] if v in drop for u in PRESETS[n]["utts"]]


def names_of(args):
    names = [n for n in PRESETS if not is_cloud_preset(n)] if args.preset == "all" else args.preset.split(",")
    for n in names:
        if n not in PRESETS:
            raise SystemExit(f"unknown preset {n!r}; --list shows them")
    return names


def dry_run(args, names):
    for name in names:
        p = PRESETS[name]
        for variant, over in p["variants"].items():
            if not wanted(args, variant):
                continue
            cfg = dict(BASE, **over)
            for utt in p["utts"]:
                if args.utts and utt not in args.utts.split(","):
                    continue
                print(" ".join(conductor_argv(cfg, utt, args.out / "runs" / f"{name}-{variant}-{utt}.json", args)))
    return 0


def bench(args, names):
    """Run the plan (holding the bench lock): 0 when every case has an accepted
    run, 3 when the hosts stayed busy past --idle-wait, 4 when some case was
    rejected --attempts times (rerun with the same --stamp)."""
    for utt in UTTERANCES:
        for wav, (_, text) in zip(wavs(utt), UTTERANCES[utt]):
            make_wav(wav, text)
    env = dict(os.environ, CONDUCTOR_CACHE=str(CACHE), HF_HOME=str(CACHE / "hf"), HF_HUB_DISABLE_TELEMETRY="1",
               PYTHONUNBUFFERED="1")

    # Only the talker paths the plan uses are probed (a cloud-only bench does
    # not wait for the gpu talker).
    paths = {dict(BASE, **over)["path"] for n in names for v, over in PRESETS[n]["variants"].items()
             if wanted(args, v)}
    support = {}
    for spec in sorted(p for p in paths if p in guard.CLOUD_TALKERS):
        if spec == "gemini" and not (os.environ.get("GEMINI_API_KEY") or "").strip():
            raise SystemExit("the gemini preset needs the Gemini key in the environment: run the bench under "
                             "../keys/with-gemini-key -- (../keys/README.md)")
        support[spec] = {"up": True, "incremental": False, "cloud": True}
        print(f"talker {spec}: a cloud talker (guard.CLOUD_TALKERS), not probed", flush=True)
    for path, url in (("gpu", args.gpu_talker), ("local", args.local_talker)):
        if path not in paths:
            continue
        if path == "gpu":
            wait_for_talker(url)
        if not talker_up(url):
            support[path] = {"up": False}
            continue
        echo = probe_prefill(args.python, url, "incremental")
        support[path] = {"up": True, "incremental": echo.get("x_prefill") == "incremental", "probe": echo}
        print(f"talker {path} ({url}): {echo}", flush=True)

    plan = []
    for name in names:
        p = PRESETS[name]
        for variant, over in p["variants"].items():
            if not wanted(args, variant):
                continue
            cfg = dict(BASE, **over)
            s = support.get(cfg["path"], {})
            if not s.get("up"):
                print(f"skip {name}/{variant}: the {cfg['path']} talker is not running", flush=True)
                continue
            if cfg["prefill"] == "incremental" and not s.get("incremental"):
                print(f"skip {name}/{variant}: the {cfg['path']} talker does not support incremental prefill",
                      flush=True)
                continue
            for utt in p["utts"]:
                if args.utts and utt not in args.utts.split(","):
                    continue
                plan.append((name, variant, cfg, utt))

    stamp = args.stamp or time.strftime("%Y%m%d-%H%M%S")
    args.stamp_used = stamp
    threshold = threshold_of(args)
    total = len(plan) * args.repeat
    i = 0
    blocked = None
    missing = []
    # Interleave repeats (round-robin over the plan) so slow drift in the
    # shared machines' load spreads over all variants.
    for k in range(1, args.repeat + 1):
        for name, variant, cfg, utt in plan:
            i += 1
            run_name = f"{stamp}-{name}-{variant or 'base'}-{utt}-r{k}"
            done = args.out / "runs" / f"{run_name}.json"
            if done.exists() and json.loads(done.read_text()).get("bench", {}).get("accepted"):
                if still_accepted(args.out, run_name, threshold):
                    continue
            talker = talker_of(cfg, args)
            try:
                blocked = run_until_accepted(args, env, threshold, run_name, name, variant, cfg, utt, k, talker,
                                             f"[{i}/{total}]")
            except HostsBusy as e:
                blocked = str(e)
            if not blocked and not done.exists():
                missing.append(run_name)
            if blocked:
                break
        if blocked:
            break
    print(summarize(args.out, stamp=stamp))
    if args.export:
        md, js = export(args.out, stamp, args.export, threshold, excluded_cases(args, names), args.exclude_why)
        print(f"exported {md} and {js}")
    if blocked:
        print(f"BLOCKED: {blocked}. Resume with --stamp {stamp}.", flush=True)
        return 3
    if missing:
        print(f"INCOMPLETE: no accepted run of {len(missing)} case(s) ({', '.join(missing[:5])}"
              f"{', ...' if len(missing) > 5 else ''}). Resume with --stamp {stamp}.", flush=True)
        return 4
    return 0


def reject(out, run_name, attempt):
    """Move a rejected attempt's files (report, log) to runs/rejected/ as -a<attempt>."""
    rejected = out / "runs" / "rejected"
    rejected.mkdir(parents=True, exist_ok=True)
    for f in out.joinpath("runs").glob(f"{run_name}.*"):
        f.rename(rejected / f"{run_name}-a{attempt}{f.suffix}")


def last_attempt(out, run_name):
    """The highest attempt number of `run_name` already in runs/rejected/ (0: none)."""
    n = 0
    for f in (out / "runs" / "rejected").glob(f"{run_name}-a*.json"):
        m = re.fullmatch(re.escape(run_name) + r"-a(\d+)", f.stem)
        if m:
            n = max(n, int(m.group(1)))
    return n


def still_accepted(out, run_name, threshold):
    """Re-check an accepted run against the current threshold (a resume after
    the threshold gained a condition, e.g. the talker recovery check). A run
    that no longer counts is rejected with the new reasons, so it is run again."""
    path = out / "runs" / f"{run_name}.json"
    data = json.loads(path.read_text())
    b = data["bench"]
    b["talker_recovery"] = guard.talker_recovery(data)
    reasons = threshold.run_reasons(b, data.get("meta"))
    if not reasons:
        path.write_text(json.dumps(data, indent=1, default=str))
        return True
    b.update(accepted=False, rejected=reasons, threshold=threshold.as_dict(),
             rechecked=time.strftime("%Y-%m-%dT%H:%M:%S%z"))
    path.write_text(json.dumps(data, indent=1, default=str))
    print(f"    {run_name} (accepted earlier) no longer counts: {'; '.join(reasons)}", flush=True)
    reject(out, run_name, max(b.get("attempt") or 1, last_attempt(out, run_name) + 1))
    return False


def run_until_accepted(args, env, threshold, run_name, name, variant, cfg, utt, k, talker, label):
    """Run until the run counts (guard.IdleThreshold), at most --attempts
    times; a rejected attempt's files move to runs/rejected/ with -a<N>
    (numbered after the attempts already there, so a resumed case keeps its
    earlier rejections). Returns a reason to stop the bench, or None."""
    first = last_attempt(args.out, run_name) + 1
    cloud = talker in guard.CLOUD_TALKERS
    for attempt in range(first, first + args.attempts):
        if not cloud and not wait_for_talker(talker, "    "):
            return f"the talker at {talker} did not come back"
        ready = wait_until_idle(args, talker, threshold)
        where = (f"cloud talker {talker}" if cloud else f"{args.talker_ssh} load {ready[1]['loadavg'][0]:.2f}")
        print(f"{label} {run_name} attempt {attempt} (load {ready[0]['loadavg'][0]:.2f}, "
              f"memory pressure {ready[0].get('memory_pressure')}, {where})", flush=True)
        report = run_one(args.python, run_name, cfg, utt, k, args, env, ready, threshold)
        data = json.loads(report.read_text())
        data["bench"].update(preset=name, variant=variant, attempt=attempt, stamp=args.stamp_used)
        report.write_text(json.dumps(data, indent=1, default=str))
        us = data.get("utterances") or [{}]
        fte = us[-1].get("from_true_end", {})
        print(f"    rc={data['bench']['rc']} turn complete {fmt(fte.get('turn_complete'))} | "
              f"audible {fmt(fte.get('audible_playback'))} | STT {fmt(fte.get('stt_result'))} | "
              f"brain done {fmt(fte.get('brain_done'))}", flush=True)
        log = args.out / "runs" / f"{run_name}.log"
        refusal = cloud_refusal(log.read_text(errors="replace")) if cloud and log.exists() else None
        if data["bench"]["accepted"] and not refusal:
            return None
        if not data["bench"]["accepted"]:
            print(f"    rejected: {'; '.join(data['bench']['rejected'])}", flush=True)
            reject(args.out, run_name, attempt)
        if refusal:
            # Kept as it is (a refused accepted run stays for the record); the bench stops.
            return f"the cloud talker {talker} refused for quota or rate: {refusal}"
    print(f"    {run_name}: no accepted run in {args.attempts} attempts", flush=True)
    return None


if __name__ == "__main__":
    sys.exit(main())
