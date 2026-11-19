#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Brain first-event bench (README.md "Brain: first useful event"): the time
from the true end of speech to the brain's first useful event, with and
without early partials, on questions that need the workspace, and where the
brain's time goes.

    ./run.sh brain --repeat 3 --stamp 20261103-m4-brain --export results/2026-11-03-m4-brain
    ./run.sh brain --list
    ./run.sh brain --summarize --stamp 20261103-m4-brain --export results/2026-11-03-m4-brain

Each run is one fresh brain (brain/run.sh --responder none --trace: a warm
Claude Code session over ACP, read-only tools, its telemetry received
locally) and one file-mode conductor conversation against the gpu talker and
STT, with STT partials every 0.5 s. A fresh brain per run, because a session
that has answered a question answers it again from memory; the brain's
start-up includes its warm-up turn, so the measured turn is a warm
session's first question, as in a real conversation.

"First useful event": the first `note` event, of a brain request that was not
superseded, that carries the answer: for "branch" it names the branch the
platform checkout is on (its .git/HEAD, read when the run starts), for
"repos" at least three of the workspace's repositories. Acknowledgements
("accepted"), progress ("working") and notes without the answer ("I could
not check ...") are not useful. It is measured from the true end of speech,
which file mode knows exactly. A run whose brain never gives the answer is
kept (it is a result: the brain failed), with no first useful event.

Variants (CASES): late (the final transcript goes to the brain once the
talker's reply is done or after --brain-wait-talker), early (--brain-early:
the stable partial goes at once) and early-facts (early, and the brain
started with --prefetch-facts: a cut prototyped here).

Only runs on idle hosts count (guard.IdleThreshold, as for bench.py), with
the exception recorded in the results file: `--load-fraction` raises the
conductor host's load limit for a results file whose load control passed
(README.md "Measurement validity"; check_brain_results.py re-checks it).

With --host-mode m1-mini (the operator's decisions: the benches run on
m1-mini under its everyday load, decided 2026-11-04, and this bench may start
its Claude Code sessions there, one at a time, each ended after its run, Q3,
decided 2026-11-07, both by Zahary Karadjov) the threshold is
guard.EverydayThreshold: both hosts' load and m1-mini's memory pressure are
recorded for every run with no limit, only runs that fail outright are
discarded, and the bench stops on critical memory pressure. The variants
alternate within each repeat (`plan()`): for each question, late, early and
early-facts back to back, the first one rotating from repeat to repeat, so
the comparisons between them see the same load. The results are everyday-use
figures (guard.EVERYDAY_LABEL), not comparable with an m4 export.

A provider usage-limit refusal (brain.usage_limit: the adapter's errorKind
"rate_limit", or Claude Code's "You've hit your ... limit · resets ..."
notice in place of an answer) is not an answer and not an unanswered result:
the run failed outright. It is rejected with its reason, and the bench stops
at once, because the limit will not clear within the run: exit 5
(EXIT_PROVIDER_LIMIT), printing the provider's reset time when it gave one,
and writing no export. The warm-up is checked the same way, right after each
brain starts, so a limit already hit stops the bench before its first
measured turn. A turn or warm-up the provider refused for the account
itself (brain.account_refusal: the adapter's errorKind
"authentication_failed", "oauth_org_not_allowed" or "billing_error", or the
organization's "Your organization has disabled Claude subscription access
for Claude Code" notice; seen 2026-11-17, when the account Agent Harbor
chose was refused by its organization) is the same kind of failure: the run
is rejected and the bench stops with exit 6 (EXIT_ACCOUNT_REFUSED), writing
no export, since no retry on that account clears it. Exit codes: 0 done, 2
another bench holds the lock, 3 the hosts did not become ready (or
m1-mini's memory pressure turned critical), 4 a run was rejected --attempts
times, 5 the provider's usage limit, 6 the provider refused the account.

With --cloud gemini (VMP-M11, Q2, decided 2026-11-17 by Zahary Karadjov:
the brain's answer spoken on the cloud path) the conversation's talker is
Gemini Live (the conductor's --talker gemini, the key from
../keys/with-gemini-key, as bench.py --preset gemini) instead of the gpu
talker; STT stays --stt. As in bench.py's cloud preset, a cloud talker has
no host of ours and no client count: each run declares it in its
configuration (`config.path`, guard.cloud_spec_of) and records
guard.cloud_talker() where the talker host's load and health would be, and
guard's thresholds then check only those records. The bench refuses to
start without GEMINI_API_KEY, and the key reaches the conductor only: each
brain starts without it (brain_env, TALKER_KEY_VARS), since the brain's
agent, and through Agent Harbor's ACP server the adapter and Claude Code,
inherit the brain's environment and need no talker key. The export records the talker (`cloud`) and
the cases it ran (`cases`: --variants × --utts), and check_brain_results.py
--cloud gemini --variants ... checks exactly those.

With --browser SERVICE (VMP-M11: the brain's answer spoken on the browser
paths, ChatGPT and Grok, Q11, decided 2026-11-18 by Zahary Karadjov:
Gemini in the browser is recorded as not measurable, so it has no browser
path here; browser_brain.py has the details) the talker is the
provider's web voice mode, driven by the browser voice backend as
browser_bench.py drives it (the question's WAV through Chromium's fake
microphone, the reply from the in-page output tap; a provider's run needs
--browser-profile or --profile-dir, and --chrome for the installed Google
Chrome), and the bench plays the conductor's part for the brain: it asks the
brain at the true end of speech with the question's words (this path has no
speech recognition of ours), and types the brain's note, in the conductor's
template, into the same voice conversation through the side channel once
the page's reply has been quiet for the conductor's grace. Each run declares
the browser talker (`config.path` "browser-SERVICE", guard.BROWSER_TALKERS)
and records guard.cloud_talker() in place of a talker host, and its run is
judged by browser_brain.browser_reasons too (the browser's isolation and
login, as browser_bench.py's, and the note's delivery). Only the variants
that ask the brain at once (early, early-facts) apply. --browser local-test
is the local voice test page: functional runs that check the pipeline, not
a measurement. check_brain_results.py --browser SERVICE checks the export.

Every export also tabulates the brain's answer spoken (`spoken`, from each
run's utterance: the first audible reply, `audible_playback`, and the note's
reply audible, `note_audible`, seconds from the true end of speech): on the
gpu and cloud paths from the conductor's report, on a browser path from the
page.

--max-load L (m1-mini mode only; as browser_bench.py's, the operator's
decision of 2026-11-17 by Zahary Karadjov, "load at most 16") starts a run
only once m1-mini's 1-minute load is at most L, and rejects a run whose
recorded load before it is above L; the export records it and the checker
re-applies it.

With --browser the conversations are paced like a person's (the operator's
approval of the browser runs, 2026-11-18, Zahary Karadjov): before every
conversation after the stamp's first, the bench waits a uniformly random
number of seconds in --pace MIN-MAX (default PROVIDER_PACE for chatgpt and
grok, 0-0 for local-test), and only then the load guard's wait for a ready
host. A bench resumed on the same --stamp pauses before its own first
conversation too, as the stamp has earlier ones. The export records the
range (`pace`) and each run's pause (`paused_s`).
"""

# cspell:ignore utts getloadavg ncpu

import argparse
import json
import os
import random
import signal
import statistics
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from urllib.parse import urlparse

import bench
import guard

HERE = Path(__file__).resolve().parent
BRAIN_RUN = HERE.parent / "brain" / "run.sh"
sys.path.insert(0, str(HERE.parent / "brain"))
sys.path.insert(0, str(bench.CONDUCTOR))
from brain import head_branch, turn_refusal, usage_limit  # noqa: E402,F401  (the brain's reading of a branch and of a refusal)
from transcripts import normalize  # noqa: E402
import browser_brain  # noqa: E402  (after the conductor and brain paths: it reads both)
SCHEMA = "voice-poc.latency.brain.v1"

# Questions that need the workspace (the brain must read it to answer).
UTTERANCES = {
    "branch": "Which branch is the platform repo on?",
    "repos": "Which repositories are in this workspace?",
}
# variant -> (conductor --brain-early, brain --prefetch-facts)
VARIANTS = {"late": (False, False), "early": (True, False), "early-facts": (True, True)}
CASES = [(v, u) for v in VARIANTS for u in UTTERANCES]
PARTIALS = 0.5
WORKSPACE = Path.home() / "ah" / "dev"
# The bench's exit when the provider refused a turn for its usage limit
# (bench_runs); 2-4 are taken (main, bench_runs).
EXIT_PROVIDER_LIMIT = 5
# The bench's exit when the provider refused the brain's account
# (brain.account_refusal): it does not clear by waiting.
EXIT_ACCOUNT_REFUSED = 6


def expected_answer(utt, workspace):
    """What a note must contain to answer `utt` in `workspace` (now)."""
    if utt == "branch":
        branch = head_branch(str(Path(workspace) / "platform"))
        return {"all_of": [branch] if branch else [], "what": f"the platform checkout's branch ({branch})"}
    repos = sorted(d.name for d in Path(workspace).iterdir()
                   if not d.name.startswith(".") and (d / ".git").exists())
    return {"at_least": 3, "of": repos, "what": "at least three of the workspace's repositories"}


def answers(note, expected):
    """True when `note` carries the answer `expected` describes (whole words,
    normalized: "agent-harbor" matches "agent harbor")."""
    if not note or not expected:
        return False
    text = f" {normalize(note)} "

    def has(name):
        return f" {normalize(name.replace('-', ' '))} " in text

    if "all_of" in expected:
        return bool(expected["all_of"]) and all(has(x) for x in expected["all_of"])
    return sum(has(x) for x in expected["of"]) >= expected["at_least"]


def wav_of(utt):
    return bench.BENCH_CACHE / "utts" / f"brain-{utt}.wav"


def run_name(stamp, variant, utt, k):
    return f"{stamp}-brain-{variant}-{utt}-r{k}"


# --------------------------------------------------------------------------
# one run
# --------------------------------------------------------------------------

# The talkers' API keys: what talkers.py's GeminiTalker reads (GEMINI_API_KEY,
# else GOOGLE_API_KEY), set for a --cloud bench by ../keys/with-gemini-key.
# Only the conductor's talker uses one.
TALKER_KEY_VARS = ("GEMINI_API_KEY", "GOOGLE_API_KEY")


def brain_env(environ=None):
    """The environment a brain starts with: the bench's (`environ`, default
    os.environ) without TALKER_KEY_VARS. The brain passes its environment on
    to its agent (brain.py's AcpAgent, or ah's ACP server and access point,
    which hand it to the adapter and Claude Code), and none of them needs a
    talker key: keeping it out keeps a third-party agent from reading it."""
    environ = os.environ if environ is None else environ
    return {k: v for k, v in environ.items() if k not in TALKER_KEY_VARS}


def start_brain(facts, log_path, port_file, args):
    """brain/run.sh on a free port in its own process group, in brain_env();
    returns (proc, url, secs to ready)."""
    if port_file.exists():
        port_file.unlink()
    argv = ["bash", str(BRAIN_RUN), "--responder", "none", "--trace", "--port", "0", "--port-file", str(port_file),
            "--cwd", str(args.workspace)]
    if facts:
        argv.append("--prefetch-facts")
    argv += brain_agent_argv(args)
    started = time.time()
    log = open(log_path, "w")
    proc = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, start_new_session=True, env=brain_env())
    while not port_file.exists():
        if proc.poll() is not None or time.time() - started > args.brain_start_wait:
            stop_brain(proc)
            raise RuntimeError(f"the brain did not start (exit {proc.poll()}); log: {log_path}")
        time.sleep(0.2)
    return proc, f"http://127.0.0.1:{port_file.read_text().strip()}", time.time() - started


def brain_agent_argv(args):
    """How the brain reaches its agent, passed through to brain/run.sh: nothing
    by default (brain.py runs its --agent's ACP adapter itself);
    --brain-ah-acp-server runs it through Agent Harbor's foreground ACP
    server, which selects the account before starting the adapter
    (agent-harbor specs/ACP.md, "Credentials"); --brain-agent-command names
    another ACP agent command (brain.py --agent-command)."""
    argv = []
    if getattr(args, "brain_ah_acp_server", False):
        argv.append("--ah-acp-server")
    command = getattr(args, "brain_agent_command", None)
    if command:
        argv += ["--agent-command", command]
    return argv


# The brain's route (brain_route) when it runs through Agent Harbor's ACP server.
AH_ACP_ROUTE = "ah-acp-server"


def ah_build(env=None):
    """The Agent Harbor build brain/run.sh --ah-acp-server runs: its `ah`
    (AH_BIN, else `ah` on PATH, as run.sh picks it), that binary's
    `ah --version` (None when it cannot be run), the commit it was built from
    when the bench is told (AH_COMMIT; None otherwise), and the adapter the
    server runs (AH_ACP_ADAPTER, run.sh's default claude-code-acp)."""
    env = brain_env(env)
    ah = env.get("AH_BIN") or "ah"
    try:
        done = subprocess.run([ah, "--version"], capture_output=True, text=True, timeout=60, env=dict(env))
        version = done.stdout.strip() if done.returncode == 0 and done.stdout.strip() else None
    except (OSError, subprocess.TimeoutExpired):
        version = None
    return {"bin": ah, "version": version, "commit": env.get("AH_COMMIT") or None,
            "adapter": env.get("AH_ACP_ADAPTER") or "claude-code-acp"}


def brain_route(args, env=None):
    """How the brain reached its agent, for the export: `brain_route`
    (AH_ACP_ROUTE through Agent Harbor's ACP server, which selected the
    session's account; "agent-command" for --brain-agent-command; "adapter"
    when brain.py ran its --agent's adapter itself), `brain_agent_argv` (what
    brain_agent_argv gave brain/run.sh) and, on AH_ACP_ROUTE, `ah_build`
    (ah_build). check_brain_results.py requires them on AH_ACP_ROUTE, so the
    results can state that the bench ran through ah's account selection."""
    argv = brain_agent_argv(args)
    if getattr(args, "brain_ah_acp_server", False):
        route = AH_ACP_ROUTE
    elif getattr(args, "brain_agent_command", None):
        route = "agent-command"
    else:
        route = "adapter"
    return {"brain_route": route, "brain_agent_argv": argv,
            "ah_build": ah_build(env) if route == AH_ACP_ROUTE else None}


def route_line(body):
    """The markdown's line naming the brain's route (check_brain_results.py
    requires it on AH_ACP_ROUTE)."""
    route = body.get("brain_route")
    if route == AH_ACP_ROUTE:
        build = body.get("ah_build") or {}
        return (f"- Brain route: {AH_ACP_ROUTE}: the brain ran through Agent Harbor's ACP server "
                f"(`{' '.join(body.get('brain_agent_argv') or [])}`), which selected each session's account "
                f"before starting its adapter ({build.get('adapter')}); ah build `{build.get('version')}`, "
                f"commit {build.get('commit') or 'not given'}.")
    return f"- Brain route: {route} (`{' '.join(body.get('brain_agent_argv') or []) or 'no extra arguments'}`)."


def stop_brain(proc):
    """Stop the brain's whole process group (run.sh, brain.py, the adapter, Claude Code)."""
    if proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
            proc.wait(timeout=20)
        except (ProcessLookupError, subprocess.TimeoutExpired):
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait(timeout=20)


def fetch_trace(url, part="requests"):
    """GET /v1/brain/trace: its "requests" (each request's trace) or its
    "warmup" (the warm-up turn's outcome, with brain.turn_refusal's "limit")."""
    with urllib.request.urlopen(url + "/v1/brain/trace", timeout=30) as r:
        return json.loads(r.read()).get(part)


def run_limit(trace, requests=()):
    """The provider's refusal among a run's brain requests, or None
    (brain.turn_refusal: the usage limit, or the account). From the brain's
    trace when it has one: the
    turn's reply text and its ACP error (message and errorKind); otherwise,
    and for a request missing from it, from the note the conductor got."""
    traced = set()
    for t in trace or []:
        traced.add(t.get("id"))
        result = next((e for e in reversed(((t.get("turn") or {}).get("trace")) or [])
                       if e.get("what") == "prompt_result"), {})
        found = turn_refusal(t.get("raw") or t.get("note"), result.get("error_kind"), result.get("error"))
        if found:
            return dict(found, request=t.get("id"))
    for r in requests or []:
        if r.get("id") not in traced:
            found = turn_refusal(r.get("note"))
            if found:
                return dict(found, request=r.get("id"))
    return None


def is_account_refusal(limit):
    """Whether a refusal (run_limit, a record's "limit") is of the account;
    one recorded before refusals had a kind is a usage limit."""
    return (limit or {}).get("kind") == "account"


def limit_reason(limit):
    if is_account_refusal(limit):
        return (f"the provider refused the brain's account ({limit.get('error_kind') or 'its notice'}): "
                f"{limit['message']!r}")
    resets = f", resets {limit['resets']}" if limit.get("resets") else ""
    return f"the provider refused the brain's turn for its usage limit{resets}: {limit['message']!r}"


def talker_of(args):
    """The talker: the browser talker's spec with --browser (guard.BROWSER_TALKERS),
    the cloud talker's with --cloud (guard.CLOUD_TALKERS; the conductor's --talker),
    else --gpu-talker."""
    browser = getattr(args, "browser", None)
    if browser:
        return browser_brain.talker_spec(browser)
    return getattr(args, "cloud", None) or args.gpu_talker


def remote_of(args):
    """The talker's spec when it has no host of ours (guard.REMOTE_TALKERS), else None."""
    talker = talker_of(args)
    return talker if talker in guard.REMOTE_TALKERS else None


def conductor_argv(early, utt, report, brain_url, args):
    argv = ["conductor.py", "--talker", talker_of(args), "--stt", args.stt, "--stt-model", args.stt_model,
            "--report-json", str(report), "--output-wav", str(report.with_suffix(".wav")),
            "--talker-prefill", "commit", "--vad-stop-secs", "0.2", "--max-wait", str(args.max_wait),
            "--stt-partials", str(PARTIALS), "--brain", brain_url, "--input-wav", str(wav_of(utt))]
    if early:
        argv.append("--brain-early")
    return argv


# --pace's default for a provider's web voice mode, seconds between conversations.
PROVIDER_PACE = (60.0, 180.0)


def parse_pace(text):
    """--pace MIN-MAX as (min, max) seconds; raises ValueError."""
    lo, sep, hi = (text or "").partition("-")
    if not sep:
        raise ValueError(f"--pace {text!r}: expected MIN-MAX seconds, e.g. 60-180")
    lo, hi = float(lo), float(hi)
    if lo < 0 or hi < lo:
        raise ValueError(f"--pace {text!r}: need 0 <= MIN <= MAX")
    return lo, hi


def pace_of(args):
    """The pause range of a --browser bench: --pace when given, else
    PROVIDER_PACE for a provider and (0, 0) for the local test page; None
    without --browser."""
    browser = getattr(args, "browser", None)
    if not browser:
        return None
    if getattr(args, "pace", None):
        return parse_pace(args.pace)
    return (0.0, 0.0) if browser == "local-test" else PROVIDER_PACE


def pause(pace, sleep=None):
    """Wait a uniformly random number of seconds in `pace`; returns it."""
    secs = round(random.uniform(*pace), 1)
    if secs > 0:
        print(f"  pacing: {secs:.1f} s before the next conversation", flush=True)
        (sleep or time.sleep)(secs)
    return secs


def run_one(name, variant, utt, k, args, env, threshold, ready, paused=None):
    """One brain + conductor run; writes runs/<name>.json (the conductor's
    report with the brain's trace and the bench record) and returns it."""
    out_dir = args.out / "runs"
    out_dir.mkdir(parents=True, exist_ok=True)
    report = out_dir / f"{name}.json"
    early, facts = VARIANTS[variant]
    before, server_before, health_before = ready
    record = {"name": name, "variant": variant, "utt": utt, "repeat": k, "load_before": before,
              "server_before": server_before, "talker_health_before": health_before, "rc": None,
              "expected": expected_answer(utt, args.workspace), "brain_agent_argv": brain_agent_argv(args),
              "paused_s": paused}
    cloud = remote_of(args)
    browser = getattr(args, "browser", None)
    if cloud:
        # The run declares its cloud or browser talker, so guard judges it as one (guard.cloud_spec_of).
        record["config"] = {"path": cloud}
    trace = []
    warm_limit = None
    try:
        proc, url, record["brain_start_secs"] = start_brain(facts, out_dir / f"{name}.brain.log",
                                                            out_dir / f"{name}.port", args)
    except RuntimeError as e:
        record.update(rc="brain failed to start", error=str(e))
        proc = None
    if proc is not None:
        # The warm-up turn is part of the brain's start: refused for the
        # provider's usage limit or for the account, the run is not measured
        # at all.
        try:
            record["warmup"] = fetch_trace(url, "warmup")
            warm_limit = (record["warmup"] or {}).get("limit")
        except OSError as e:
            record["warmup_error"] = str(e)
        if warm_limit:
            record["rc"] = ("account refused at the warm-up" if is_account_refusal(warm_limit)
                            else "provider usage limit at the warm-up")
            stop_brain(proc)
            proc = None
    if proc is not None:
        try:
            if browser:
                # The browser's page is the talker and this bench the conductor (browser_brain).
                record["rc"] = browser_brain.run_turn(args, name, UTTERANCES[utt], wav_of(utt), url, report,
                                                      brain_env())
            else:
                with open(out_dir / f"{name}.log", "w") as f:
                    try:
                        record["rc"] = subprocess.run(
                            [args.python, *conductor_argv(early, utt, report, url, args)], cwd=bench.CONDUCTOR,
                            stdout=f, stderr=subprocess.STDOUT, env=env, timeout=args.max_wait + 180).returncode
                    except subprocess.TimeoutExpired:
                        record["rc"] = "timeout"
            time.sleep(1.0)  # the last telemetry batch (exported every 0.25 s)
            try:
                trace = fetch_trace(url) or []
            except OSError as e:
                record["trace_error"] = str(e)
        finally:
            stop_brain(proc)
    record["load_after"] = guard.host_load()
    record["server_after"] = guard.cloud_talker(cloud) if cloud else guard.server_load(args.talker_ssh)
    wav = report.with_suffix(".wav")
    if wav.exists():
        wav.unlink()
    data = json.loads(report.read_text()) if report.exists() else {"utterances": []}
    record["talker_recovery"] = guard.talker_recovery(data)
    record["threshold"] = threshold.as_dict()
    # A refused turn is in measurement_reasons (the checker applies it too);
    # a refused warm-up is in no record the checker sees, so it is added here.
    record["limit"] = (dict(warm_limit, request="warm-up") if warm_limit
                       else run_limit(trace, data.get("brain_requests")))
    record["rejected"] = ([limit_reason(warm_limit)] if warm_limit else []) + (
        threshold.run_reasons(record, data.get("meta")) + measurement_reasons(data, trace, early, record["expected"]))
    if browser and not warm_limit:
        record["rejected"] += browser_brain.browser_reasons(data, browser)
    record["rejected"] += max_load_reasons(record, getattr(args, "max_load", None))
    record["accepted"] = not record["rejected"]
    data["brain_trace"] = trace
    data["bench"] = record
    report.write_text(json.dumps(data, indent=1, default=str))
    return report, data


def max_load_reasons(record, max_load):
    """--max-load: a run whose conductor host's 1-minute load before it is above the limit."""
    before = ((record.get("load_before") or {}).get("loadavg") or [None])[0]
    if max_load is not None and isinstance(before, (int, float)) and before > max_load:
        return [f"conductor host load before {before:.2f} > --max-load {max_load:g}"]
    return []


def measurement_reasons(data, trace, early, expected):
    """Why a run has no valid brain measurement (the hosts' load is guard's).
    A brain that answers wrongly or not at all is a result, not a reason."""
    m = measure(data, trace, expected)
    if m is None:
        return ["no utterance in the report"]
    out = []
    limit = run_limit(trace, data.get("brain_requests"))
    if limit:
        out.append(limit_reason(limit))
    if not m["requests"]:
        out.append("the brain was never asked")
    elif m["breakdown"] is None:
        out.append("no breakdown for the answering request")
    elif m["breakdown"].get("model_secs") is None:
        out.append("no model telemetry for the answering request")
    if early and not m["sent_early"]:
        out.append("--brain-early, but no request carried a stable partial")
    if not early and m["sent_early"]:
        out.append("an early request without --brain-early")
    return out


# --------------------------------------------------------------------------
# what a run measured (the checker recomputes it with the same function)
# --------------------------------------------------------------------------

def measure(data, trace, expected):
    """The brain numbers of one run, from its conductor report, brain trace
    and expected answer (seconds from the true end of speech)."""
    if not data.get("utterances"):
        return None
    u = data["utterances"][0]
    fte = u.get("from_true_end", {})
    reqs = data.get("brain_requests", [])
    eos = u.get("true_speech_end")
    live = [r for r in reqs if not r.get("superseded")]
    # The request whose note is the brain's answer: the first that answers, else the first with a note,
    # else the last one asked.
    noted = [r for r in live if r.get("first_note")]
    useful = next((r for r in noted if answers(r.get("note"), expected)), None)
    answering = useful or (noted[0] if noted else (live[-1] if live else None))
    by_id = {t["id"]: t for t in trace}
    served = by_id.get(answering["id"]) if answering else None
    early_req = next((r for r in reqs if r.get("early")), None)

    def rel(t):
        return None if t is None or eos is None else round(t - eos, 3)

    accepted = next((e["t"] for e in (answering or {}).get("stream", []) if e["event"] == "accepted"), None)
    return {
        "first_useful": rel(useful["first_note"]) if useful else None,
        "first_note": fte.get("brain_first_note"),
        "answered": useful is not None,
        "sent": rel(answering["sent"]) if answering else None,
        "accepted": rel(accepted),
        "brain_done": rel(answering.get("done")) if answering else None,
        "stt_final": fte.get("stt_result"),
        "sent_early": early_req is not None,
        "early_sent": rel(early_req["sent"]) if early_req else None,
        "early_change": (u.get("early") or {}).get("change"),
        "requests": [{"id": r["id"], "early": r.get("early"), "amends": r.get("amends"), "status": r.get("status"),
                      "superseded": bool(r.get("superseded")), "note": r.get("note"), "sent": rel(r["sent"]),
                      "done": rel(r.get("done")), "first_note": rel(r.get("first_note"))} for r in reqs],
        "note": answering.get("note") if answering else None,
        "transcript": u.get("transcript"),
        "early_text": (u.get("early") or {}).get("text"),
        "breakdown": served.get("breakdown") if served else None,
    }


# --------------------------------------------------------------------------
# the plan
# --------------------------------------------------------------------------

def accepted_runs(out, stamp):
    """name -> report of every accepted run of `stamp`. A run the bench
    accepted although the provider refused its turn, for its usage limit or
    for the account (a bench before EXIT_PROVIDER_LIMIT accepted the first,
    one before EXIT_ACCOUNT_REFUSED the second), is not one: resuming the
    stamp runs it again."""
    found = {}
    for path in sorted((out / "runs").glob(f"{stamp}-brain-*.json")):
        data = json.loads(path.read_text())
        if data.get("bench", {}).get("accepted") and not run_limit(data.get("brain_trace"),
                                                                   data.get("brain_requests")):
            found[path.stem] = data
    return found


def stamp_conversations(out, stamp):
    """How many conversations of `stamp` the cache holds: its runs and its
    rejected attempts, the records export reads (and check_brain_results'
    check_pace orders), whether a run was accepted or not."""
    return sum(1 for d in (out / "runs", out / "runs" / "rejected") for _ in d.glob(f"{stamp}-brain-*.json"))


def last_attempt(out, name):
    rejected = out / "runs" / "rejected"
    return max((int(p.stem.rsplit("-a", 1)[1]) for p in rejected.glob(f"{name}-a*.json")), default=0)


def plan(repeat, cases, alternate=False):
    """The order of the runs: [(variant, utt, k)]. Interleaved by repeat:
    repeat k of every case before repeat k + 1, so a slow stretch of the
    remote model does not land on one variant. With `alternate` (m1-mini)
    each question's variants run back to back, A/B/C, the first variant
    rotating with k, so that each comparison sees the same everyday load."""
    if not alternate:
        return [(v, u, k) for k in range(1, repeat + 1) for v, u in cases]
    variants = list(dict.fromkeys(v for v, _ in cases))
    utts = list(dict.fromkeys(u for _, u in cases))
    out = []
    for k in range(1, repeat + 1):
        order = variants[(k - 1) % len(variants):] + variants[:(k - 1) % len(variants)]
        out += [(v, u, k) for u in utts for v in order if (v, u) in cases]
    return out


def bench_runs(args):
    for utt, text in UTTERANCES.items():
        bench.make_wav(wav_of(utt), text)
    # The conductor's environment: the bench's, with a --cloud talker's key
    # (the brain's has none: brain_env).
    env = dict(os.environ, CONDUCTOR_CACHE=str(bench.CACHE), HF_HOME=str(bench.CACHE / "hf"),
               HF_HUB_DISABLE_TELEMETRY="1", PYTHONUNBUFFERED="1")
    threshold = threshold_of(args)
    talker = talker_of(args)
    if talker in guard.REMOTE_TALKERS:
        # A cloud or browser talker is not probed (no host or /health of ours); Gemini needs its key.
        if talker == "gemini" and not (os.environ.get("GEMINI_API_KEY") or "").strip():
            raise SystemExit("--cloud gemini needs the Gemini key in the environment: run the bench under "
                             "../keys/with-gemini-key -- (../keys/README.md)")
    else:
        bench.wait_for_talker(talker)
    done = accepted_runs(args.out, args.stamp)
    everyday = isinstance(threshold, guard.EverydayThreshold)
    pace = pace_of(args)
    # Resumed on the same --stamp (after exit 5, or any rerun), the bench
    # continues the stamp's export: its first conversation is paced too.
    conversations = stamp_conversations(args.out, args.stamp)
    for variant, utt, k in plan(args.repeat, cases_of(args), alternate=everyday):
        name = run_name(args.stamp, variant, utt, k)
        if name in done:
            continue
        for attempt in range(last_attempt(args.out, name) + 1, last_attempt(args.out, name) + args.attempts + 1):
            # Paced like a person: a pause before every conversation after the stamp's first, then the load guard.
            paused = None if pace is None else (pause(pace) if conversations else 0.0)
            conversations += 1
            try:
                ready = bench.wait_until_idle(args, talker, threshold)
            except bench.HostsBusy as e:
                print(f"BLOCKED: {e}", flush=True)
                return 3
            print(f"{name} (attempt {attempt}): load {ready[0]['loadavg'][0]:.2f}", flush=True)
            report, data = run_one(name, variant, utt, k, args, env, threshold, ready, paused)
            m = measure(data, data["brain_trace"], data["bench"]["expected"]) or {}
            limit = data["bench"].get("limit")
            if limit:
                # Rejected (measurement_reasons), and not worth another
                # attempt or another run: the limit holds until it resets,
                # and an account refusal until another account is used.
                reject(args.out, name, attempt)
                print(f"  rejected: {'; '.join(data['bench']['rejected'])}", flush=True)
                if is_account_refusal(limit):
                    print(f"STOPPED: the provider refused the brain's account ({limit['request']}, "
                          f"{limit.get('error_kind') or 'its notice'}): {limit['message']!r}. Not an unanswered "
                          f"result: the run failed. Rerun on an account the provider accepts "
                          f"(exit {EXIT_ACCOUNT_REFUSED}).", flush=True)
                    return EXIT_ACCOUNT_REFUSED
                print(f"STOPPED: the provider's usage limit ({limit['request']}): {limit['message']!r}; "
                      f"{'resets ' + limit['resets'] if limit.get('resets') else 'no reset time given'}. "
                      f"Rerun when it has reset (exit {EXIT_PROVIDER_LIMIT}).", flush=True)
                return EXIT_PROVIDER_LIMIT
            if data["bench"]["accepted"]:
                print(f"  accepted: first useful {m.get('first_useful')} s from the end of speech "
                      f"(answered {m.get('answered')}), sent {m.get('sent')}, note {str(m.get('note'))[:80]!r}",
                      flush=True)
                break
            print(f"  rejected: {'; '.join(data['bench']['rejected'])}", flush=True)
            reject(args.out, name, attempt)
        else:
            print(f"BLOCKED: {name} rejected {args.attempts} times", flush=True)
            return 4
    return 0


def reject(out, name, attempt):
    """Move run `name`'s files to runs/rejected/, as attempt `attempt`."""
    rejected = out / "runs" / "rejected"
    rejected.mkdir(parents=True, exist_ok=True)
    for f in (out / "runs").glob(f"{name}.*"):
        f.rename(rejected / f"{name}-a{attempt}{f.suffix}" if f.suffix != ".log" or ".brain" not in f.name
                 else rejected / f"{name}-a{attempt}.brain.log")


def cases_of(args):
    variants = getattr(args, "variants", None)
    utts = getattr(args, "utts", None)
    variants = variants.split(",") if variants else list(VARIANTS)
    utts = utts.split(",") if utts else list(UTTERANCES)
    for v in variants:
        if v not in VARIANTS:
            raise SystemExit(f"unknown variant {v!r}; --list shows them")
    for u in utts:
        if u not in UTTERANCES:
            raise SystemExit(f"unknown utterance {u!r}; --list shows them")
    return [(v, u) for v in variants for u in utts]


def threshold_of(args):
    """guard.IdleThreshold (with --load-fraction when given), or
    guard.EverydayThreshold with --host-mode m1-mini: bench.threshold_of."""
    return bench.threshold_of(args)


# --------------------------------------------------------------------------
# results files
# --------------------------------------------------------------------------

def iqr(values):
    return [round(bench.pct(values, 0.25), 3), round(bench.pct(values, 0.75), 3)] if values else None


def summary(runs):
    """Per case: medians and IQRs of the first useful event and its parts (seconds)."""
    out = []
    for variant, utt in CASES:
        rs = [r for r in runs if r["variant"] == variant and r["utt"] == utt]
        if not rs:
            continue

        def med(key, sub=None):
            vals = [(r["measured"]["breakdown"] or {}).get(key) if sub else r["measured"].get(key) for r in rs]
            vals = [v for v in vals if isinstance(v, (int, float))]
            return round(statistics.median(vals), 3) if vals else None

        first = [r["measured"]["first_useful"] for r in rs if r["measured"]["first_useful"] is not None]
        out.append({"variant": variant, "utt": utt, "runs": len(rs),
                    "answered": sum(r["measured"]["answered"] for r in rs),
                    "first_useful_median": med("first_useful"), "first_useful_iqr": iqr(first),
                    "first_note_median": med("first_note"), "sent_median": med("sent"),
                    "accepted_median": med("accepted"),
                    "wall_median": med("wall", True), "model_median": med("model_secs", True),
                    "model_ttft_median": med("model_ttft_secs", True), "tools_median": med("tool_secs_outside_model", True),
                    "other_median": med("other_secs", True), "hooks_median": med("hook_secs", True),
                    "before_first_model_call_median": med("before_first_model_call", True),
                    "model_calls_median": statistics.median([len((r["measured"]["breakdown"] or {}).get("model_calls", []))
                                                             for r in rs]),
                    "tool_calls_median": statistics.median([len((r["measured"]["breakdown"] or {}).get("tools", []))
                                                            for r in rs])})
    return out


def spoken_summary(runs):
    """Per case: the brain's answer spoken (SP8, specs/Voice-Backend-System.md
    "Benchmark Harness"), from each run's utterance (seconds from the true end
    of speech): the first audible reply (`audible_playback`), when the note
    was handed to the talker (`note_injected`) and when its reply was audible
    (`note_audible`), medians, with the IQR and count of the runs that spoke
    the note."""
    out = []
    for variant, utt in CASES:
        rs = [r for r in runs if r["variant"] == variant and r["utt"] == utt]
        if not rs:
            continue

        def vals(key):
            fe = [((r.get("utterance") or {}).get("from_true_end") or {}).get(key) for r in rs]
            return [v for v in fe if isinstance(v, (int, float))]

        def med(values):
            return round(statistics.median(values), 3) if values else None

        note = vals("note_audible")
        out.append({"variant": variant, "utt": utt, "runs": len(rs), "first_audible_median": med(vals("audible_playback")),
                    "note_injected_median": med(vals("note_injected")), "note_audible_median": med(note),
                    "note_audible_iqr": iqr(note), "spoken": len(note)})
    return out


def browser_path(service):
    """What an export on a browser path records about how it was run (browser_brain)."""
    return {"service": service, "talker": browser_brain.talker_spec(service), "kind": browser_brain.kind_of(service),
            "question": "the question's words (UTTERANCES), sent to the brain at the true end of speech",
            "note_template": browser_brain.NOTE_TEMPLATE, "note_grace_secs": browser_brain.NOTE_GRACE_SECS,
            "ask_tolerance_secs": browser_brain.ASK_TOLERANCE_SECS}


def spoken_rows(body):
    """The markdown rows of the spoken table (check_brain_results.py looks for each)."""
    rows = []
    for s in body.get("spoken") or []:
        q = s["note_audible_iqr"] or [None, None]
        rows.append(f"| {s['variant']} | {s['utt']} | {s['spoken']}/{s['runs']} | {fmt(s['first_audible_median'])} | "
                    f"{fmt(s['note_injected_median'])} | **{fmt(s['note_audible_median'])}** "
                    f"({fmt(q[0])}–{fmt(q[1])}) |")
    return rows


def run_line(name, data):
    b = data["bench"]
    return {"name": name, "variant": b["variant"], "utt": b["utt"], "repeat": b["repeat"], "accepted": b["accepted"],
            "rejected": b["rejected"], "threshold": b["threshold"], "load_before": b["load_before"],
            "load_after": b["load_after"], "server_before": b["server_before"], "server_after": b["server_after"],
            "talker_health_before": b["talker_health_before"], "talker_recovery": b["talker_recovery"],
            "paused_s": b.get("paused_s"),
            "talker_clients_max": data.get("meta", {}).get("talker_clients_max"),
            "feed_lag_max": data.get("meta", {}).get("feed_lag_max"), "rc": b["rc"],
            "brain_start_secs": b.get("brain_start_secs"), "expected": b["expected"],
            "brain_trace": data.get("brain_trace", []), "brain_requests": data.get("brain_requests", []),
            "utterance": (data.get("utterances") or [None])[0], "brain_agent_argv": b.get("brain_agent_argv"),
            "config": b.get("config"), "browser": data.get("browser"),
            "measured": measure(data, data.get("brain_trace", []), b["expected"])}


def export(args, stem):
    """STEM.json (every run and rejected attempt, the summary, the control)
    and STEM.md for latency/results/."""
    runs, rejected = [], []
    for path in sorted((args.out / "runs").glob(f"{args.stamp}-brain-*.json")):
        runs.append(run_line(path.stem, json.loads(path.read_text())))
    for path in sorted((args.out / "runs" / "rejected").glob(f"{args.stamp}-brain-*.json")):
        rejected.append(run_line(path.stem, json.loads(path.read_text())))
    # A run accepted by a bench that did not yet recognise the provider's
    # refusal (its usage limit, or the account) counts as rejected
    # (run_limit), as on a resume.
    for r in runs:
        limit = r["accepted"] and run_limit(r["brain_trace"], r["brain_requests"])
        if limit:
            r.update(accepted=False, rejected=r["rejected"] + [limit_reason(limit)])
            rejected.append(r)
    runs = [r for r in runs if r["accepted"]]
    control = json.loads(Path(args.control).read_text()) if args.control else None
    body = {"schema": SCHEMA, "stamp": args.stamp, "host": os.uname().nodename, "workspace": str(args.workspace),
            "utterances": UTTERANCES, "variants": {v: {"brain_early": e, "prefetch_facts": f}
                                                    for v, (e, f) in VARIANTS.items()},
            "partials_secs": PARTIALS, "repeat": args.repeat, "threshold": threshold_of(args).as_dict(),
            "host_mode": bench.host_mode_of(threshold_of(args)),
            "load_control": control, "cloud": getattr(args, "cloud", None),
            "browser": getattr(args, "browser", None), "max_load": getattr(args, "max_load", None),
            "pace": list(pace_of(args)) if pace_of(args) is not None else None,
            "cases": [list(c) for c in cases_of(args)], **brain_route(args), "runs": runs, "rejected": rejected,
            "summary": summary(runs), "spoken": spoken_summary(runs)}
    if body["browser"]:
        body["browser_path"] = browser_path(body["browser"])
    stem = Path(stem)
    stem.parent.mkdir(parents=True, exist_ok=True)
    stem.with_suffix(".json").write_text(json.dumps(body, indent=1, default=str) + "\n")
    stem.with_suffix(".md").write_text(markdown(body) + "\n")
    return stem.with_suffix(".json"), stem.with_suffix(".md")


def control_record(line):
    """One run as the load control compares it (check_brain_results.CONTROL_METRICS)."""
    m = line["measured"]
    return {"name": line["name"], "started": line["load_before"]["at"], "load_before": line["load_before"]["loadavg"][0],
            "load_after": line["load_after"]["loadavg"][0], "ncpu": line["load_before"]["ncpu"],
            "first_note": m["first_note"], "sent": m["sent"], "other": (m["breakdown"] or {}).get("other_secs")}


def build_control(args):
    """The load control's JSON from two stamps' accepted runs: --reference-stamp
    (taken at the default limit) and --loaded-stamp (at --load-fraction), with
    the criterion fixed beforehand in --criterion (its file's text and
    fixed_at). The decision is check_brain_results.control_verdict's."""
    import check_brain_results as checker

    criterion = json.loads(Path(args.criterion).read_text())
    groups = {}
    for key, stamp in (("reference", args.reference_stamp), ("loaded", args.loaded_stamp)):
        groups[key] = [control_record(run_line(p.stem, json.loads(p.read_text())))
                       for p in sorted((args.out / "runs").glob(f"{stamp}-brain-*.json"))
                       if json.loads(p.read_text())["bench"]["accepted"]]
    control = {"criterion": criterion, "reference_stamp": args.reference_stamp, "loaded_stamp": args.loaded_stamp,
               **groups}
    passes, problems, results = checker.control_verdict(control)
    control.update(decision="pass" if passes else "fail", metrics=results, problems=problems,
                   summary="; ".join(f"{k}: {v.get('difference')} s vs IQR {v.get('reference_iqr')}, p {v.get('p')}"
                                     for k, v in results.items()))
    Path(args.control).write_text(json.dumps(control, indent=1) + "\n")
    return control


def fmt(v):
    return "–" if v is None else f"{v:.2f}"


def table_rows(body):
    """The markdown rows of the summary table (check_brain_results.py looks for each)."""
    rows = []
    for s in body["summary"]:
        q = s["first_useful_iqr"] or [None, None]
        rows.append(f"| {s['variant']} | {s['utt']} | {s['answered']}/{s['runs']} | "
                    f"**{fmt(s['first_useful_median'])}** ({fmt(q[0])}–{fmt(q[1])}) | {fmt(s['first_note_median'])} | "
                    f"{fmt(s['sent_median'])} | {fmt(s['wall_median'])} | {fmt(s['model_median'])} "
                    f"({s['model_calls_median']:g}) | {fmt(s['tools_median'])} ({s['tool_calls_median']:g}) | "
                    f"{fmt(s['hooks_median'])} | {fmt(s['other_median'])} |")
    return rows


def markdown(body):
    loads = [r["load_before"]["loadavg"][0] for r in body["runs"]] + [r["load_after"]["loadavg"][0]
                                                                       for r in body["runs"]]
    th = body["threshold"]
    everyday = body.get("host_mode") == "m1-mini"
    lines = [f"# Brain first useful event ({body['stamp']})", "",
             "Generated by `latency/brain_bench.py --export`; checked by `latency/check_brain_results.py`"
             f"{' --host-mode m1-mini' if everyday else ''}.", ""]
    if everyday:
        lines += [f"**{guard.EVERYDAY_LABEL}**", ""]
    lines += ["## Validity", ""]
    if body.get("cloud"):
        lines += [f"- Talker: the cloud talker {body['cloud']} ({guard.CLOUD_TALKERS.get(body['cloud'])}; "
                  "brain_bench.py --cloud): no talker host or client count of ours, so each run records "
                  "guard.cloud_talker() in their place and the talker host's load column reads –. STT: "
                  "gpu-server-002, as with the gpu talker; its load is not recorded on this path.",
                  f"- Cases: {', '.join(f'{v}/{u}' for v, u in body.get('cases') or [])}."]
    if body.get("browser"):
        bp = body.get("browser_path") or browser_path(body["browser"])
        lines += [f"- Talker: the {body['browser']} web voice mode in a browser (brain_bench.py --browser; "
                  f"{guard.REMOTE_TALKERS.get(bp['talker'])}): the question's WAV through Chromium's fake microphone, "
                  "the replies from the in-page output tap (browser_bench.py's backend); no talker host or client "
                  "count of ours, so each run records guard.cloud_talker() in their place and the talker host's "
                  "load column reads –. No speech recognition of ours on this path: the brain gets the question's "
                  "own words at the true end of speech. The brain's note is typed into the same voice conversation "
                  f"(the conductor's template, on one line) once the page's reply has been quiet for "
                  f"{bp['note_grace_secs']} s (the conductor's grace).",
                  f"- Cases: {', '.join(f'{v}/{u}' for v, u in body.get('cases') or [])}."]
        if bp["kind"] == "functional":
            lines.append("- **Functional, not a latency measurement**: the local voice test page answers after "
                         "its own constant delays.")
    if body.get("pace") is not None:
        paused = [r["paused_s"] for r in body["runs"] if isinstance(r.get("paused_s"), (int, float))]
        lines.append(f"- Pacing: before every conversation after the first, a random pause of "
                     f"{body['pace'][0]:g}–{body['pace'][1]:g} s (`--pace`), then the load guard; the accepted runs' "
                     f"pauses: {', '.join(f'{p:g}' for p in paused) or 'none'} s.")
    if body.get("max_load") is not None:
        lines.append(f"- Load limit: each run started with the conductor host's 1-minute load at most "
                     f"{body['max_load']:g} (`--max-load`; the operator's decision of 2026-11-17 by Zahary "
                     "Karadjov, \"load at most 16\").")
    if everyday:
        server = [r["server_before"]["loadavg"][0] for r in body["runs"] if (r.get("server_before") or {}).get("loadavg")]
        if body.get("browser"):
            # No talker host and no conductor feed (the browser plays its own fake microphone; guard).
            talker_rules = ("load average and memory pressure before and after are recorded with no limit; the "
                            "talker has no host of ours (guard.BROWSER_TALKERS). ")
        else:
            talker_rules = ("load average and memory pressure before and after, and its feed lag, are recorded with "
                            "no limit; so is the talker host's load (gpu-server-002, decided 2026-11-07 by Zahary "
                            "Karadjov), whose GPUs must be idle before a run; the talker client and recovery rules "
                            "are guard.IdleThreshold's. ")
        lines += [f"- Conductor host {body['host']} (m1-mini everyday mode, guard.EverydayThreshold): every run's "
                  + talker_rules + "Only runs that fail outright are discarded. Each question's variants ran back "
                  "to back, the first rotating by repeat (brain_bench.plan).",
                  f"- Accepted runs: {len(body['runs'])}; rejected attempts: {len(body['rejected'])}. m1-mini 1-min "
                  f"load of the accepted runs (before and after): {fmt(min(loads) if loads else None)}–"
                  f"{fmt(max(loads) if loads else None)}"
                  + ("." if body.get("browser") else f"; gpu-server-002 before: "
                     f"{fmt(min(server) if server else None)}–{fmt(max(server) if server else None)}.")]
    else:
        lines += [f"- Conductor host {body['host']}; every run's load before and after is in the JSON. Load limit: "
                  f"{th['load_fraction']} × logical CPUs (1-minute load average), memory pressure "
                  f"{th['memory_pressure']}, feed lag ≤ {th['feed_lag_max']} s; talker host and talker client rules "
                  "as in guard.IdleThreshold.",
                  f"- Accepted runs: {len(body['runs'])}; rejected attempts: {len(body['rejected'])}. m4 load of the "
                  f"accepted runs (before and after): {fmt(min(loads) if loads else None)}–"
                  f"{fmt(max(loads) if loads else None)}."]
    if body.get("brain_route"):
        lines.append(route_line(body))
    if body.get("load_control"):
        c = body["load_control"]
        lines.append(f"- Load control: {c.get('decision')} ({c.get('summary', '')}). Criterion, fixed before "
                     f"the runs: {c.get('criterion', {}).get('text', '')}")
    lines += ["", "## First useful event, seconds from the true end of speech", "",
              "First useful = the first `note` event, of a brain request that was not superseded, that "
              "carries the answer (brain_bench.answers); answered = runs with one. First note = the first "
              "note at all. Sent = when the answering request left the conductor. The rest is the answering "
              "turn's breakdown (brain/telemetry.py): wall = prompt sent → result; model = Claude Code's model "
              "requests (count); tools = tool execution outside model time (count of tool calls); hooks = the "
              "user's Claude Code hooks; other = the rest (prompt assembly, adapter and ACP plumbing). Medians "
              "over the runs (first useful: over the answered ones, with its IQR).", "",
              "| variant | question | answered | first useful (IQR) | first note | sent | wall | model (calls) "
              "| tools (calls) | hooks | other |",
              "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    lines += table_rows(body)
    if body.get("spoken") is not None:
        lines += ["", "## The brain's answer spoken, seconds from the true end of speech", "",
                  "First audible reply = the talker's (or page's) reply to the question; note handed over = the "
                  "brain's note given to the talker (on a browser path: handed to the side channel); note audible = the "
                  "talker's reply carrying the note became audible (the first 20 ms window above RMS 300). "
                  "Medians over the runs (note audible: over the runs that spoke the note, with its IQR).", "",
                  "| variant | question | spoken | first audible reply | note handed over | note audible (IQR) |",
                  "| --- | --- | --- | --- | --- | --- |"]
        lines += spoken_rows(body)
    if everyday:
        lines += ["", "## Runs", "", "In the order they ran.", "",
                  "| run | m1-mini load before/after | memory pressure before/after | "
                  f"{'talker host (cloud: none)' if body.get('cloud') or body.get('browser') else 'gpu-server-002'} "
                  "load before/after "
                  "| first useful | first note | sent | note |",
                  "| --- | --- | --- | --- | --- | --- | --- | --- |"]
        for r in sorted(body["runs"], key=lambda r: r["load_before"].get("at") or 0):
            m = r["measured"]
            lines.append(f"| {r['name']} | {r['load_before']['loadavg'][0]:.2f} / {r['load_after']['loadavg'][0]:.2f} | "
                         f"{r['load_before'].get('memory_pressure')} / {r['load_after'].get('memory_pressure')} | "
                         f"{fmt((r.get('server_before') or {}).get('loadavg', [None])[0])} / "
                         f"{fmt((r.get('server_after') or {}).get('loadavg', [None])[0])} | "
                         f"{fmt(m['first_useful'])} | {fmt(m['first_note'])} | {fmt(m['sent'])} | "
                         f"{(m['note'] or '').replace('|', '/')[:90]} |")
        return "\n".join(lines)
    lines += ["", "## Runs", "", "| run | m4 load before/after | first useful | first note | sent | note |",
              "| --- | --- | --- | --- | --- | --- |"]
    for r in body["runs"]:
        m = r["measured"]
        lines.append(f"| {r['name']} | {r['load_before']['loadavg'][0]:.2f} / {r['load_after']['loadavg'][0]:.2f} | "
                     f"{fmt(m['first_useful'])} | {fmt(m['first_note'])} | {fmt(m['sent'])} | "
                     f"{(m['note'] or '').replace('|', '/')[:90]} |")
    return "\n".join(lines)


def browser_args_problem(args):
    """Why the --browser, --cloud and --max-load options do not go together, or None."""
    browser = getattr(args, "browser", None)
    if browser and getattr(args, "cloud", None):
        return "--browser and --cloud are exclusive: one talker"
    if browser:
        variants = (args.variants or ",".join(VARIANTS)).split(",") if not getattr(args, "list", False) else []
        late = [v for v in variants if v in VARIANTS and not VARIANTS[v][0]]
        if late:
            return (f"--browser asks the brain at once (early variants only); not {', '.join(late)}: pass "
                    "--variants early-facts (or early)")
        if browser != "local-test" and not (args.browser_profile or args.profile_dir) and not args.summarize:
            return "--browser-profile or --profile-dir is required for a provider (the operator's signed-in profile)"
        if args.browser_profile and args.profile_dir:
            return "--browser-profile and --profile-dir are exclusive"
        if args.chrome and browser == "local-test":
            return "--chrome is for provider runs (the local page keeps Playwright's defaults)"
    elif args.browser_profile or args.profile_dir or args.chrome or getattr(args, "pace", None):
        return "--browser-profile, --profile-dir, --chrome and --pace go with --browser"
    if getattr(args, "pace", None):
        try:
            parse_pace(args.pace)
        except ValueError as e:
            return str(e)
    if args.max_load is not None and args.host_mode != "m1-mini":
        return "--max-load applies with --host-mode m1-mini (the m4 mode has guard.IdleThreshold's load limit)"
    if args.max_load is not None and not args.max_load > 0:
        return "--max-load must be a positive load"
    return None


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--variants", help="only these variants (comma-separated)")
    ap.add_argument("--utts", help="only these questions (comma-separated)")
    ap.add_argument("--stamp", default=time.strftime("%Y%m%d-%H%M%S"), help="run-name prefix (resume: the same)")
    ap.add_argument("--export", metavar="STEM", help="also write STEM.json and STEM.md")
    ap.add_argument("--control", help="the load control's JSON, recorded in the export")
    ap.add_argument("--summarize", action="store_true", help="only write the export from the saved runs")
    ap.add_argument("--build-control", action="store_true",
                    help="write --control from --reference-stamp's and --loaded-stamp's runs and --criterion")
    ap.add_argument("--reference-stamp")
    ap.add_argument("--loaded-stamp")
    ap.add_argument("--criterion", help="the load control's criterion (JSON with text, metrics, alpha, fixed_at), "
                                        "written before its first run")
    ap.add_argument("--load-fraction", type=float, help="conductor host load limit as a fraction of its CPUs "
                                                        "(default guard.IdleThreshold's 0.25; m4 only)")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold; the variants alternate within each repeat)")
    ap.add_argument("--gpu-talker", default=bench.GPU_TALKER)
    ap.add_argument("--cloud", choices=sorted(guard.CLOUD_TALKERS),
                    help="talk through this cloud talker (conductor --talker gemini; the key from "
                         "../keys/with-gemini-key) instead of --gpu-talker")
    ap.add_argument("--browser", choices=browser_brain.SERVICES,
                    help="talk through this web voice mode in a browser (browser_brain.py); local-test is the local "
                         "voice test page (functional runs)")
    ap.add_argument("--browser-profile", metavar="NAME",
                    help="--browser: the provider's managed Agent Browser Profile (as browser_bench.py's)")
    ap.add_argument("--profile-dir", type=Path, help="--browser: a provider's logged-in Chromium profile")
    ap.add_argument("--chrome", action="store_true",
                    help="--browser: the installed Google Chrome, not Playwright's Chromium (a provider only)")
    ap.add_argument("--reply-timeout", type=float, default=60,
                    help="--browser: seconds to wait for the page's reply (default %(default)s)")
    ap.add_argument("--note-reply-wait", type=float, default=30,
                    help="--browser: seconds to watch the page after typing the note (default %(default)s)")
    ap.add_argument("--keep-wav", action="store_true", help="--browser: keep the fed and captured WAVs")
    ap.add_argument("--pace", metavar="MIN-MAX",
                    help="--browser: seconds to pause, uniformly at random, before every conversation after the "
                         f"first (default {PROVIDER_PACE[0]:g}-{PROVIDER_PACE[1]:g} for a provider, 0-0 for "
                         "local-test)")
    ap.add_argument("--max-load", type=float, metavar="L",
                    help="m1-mini mode: start a run only once the 1-minute load is at most L, and reject a run "
                         "recorded above it (as browser_bench.py's)")
    ap.add_argument("--stt", default=bench.GPU_STT)
    ap.add_argument("--stt-model", default=bench.STT_MODEL)
    ap.add_argument("--workspace", type=Path, default=WORKSPACE, help="the brain's --cwd (read-only)")
    ap.add_argument("--max-wait", type=float, default=120, help="conductor --max-wait (default %(default)s)")
    ap.add_argument("--brain-start-wait", type=float, default=240)
    ap.add_argument("--brain-ah-acp-server", action="store_true",
                    help="run the brain's agent through Agent Harbor's foreground ACP server (brain/run.sh "
                         "--ah-acp-server), so the session's account is selected by Agent Harbor")
    ap.add_argument("--brain-agent-command", metavar="CMD",
                    help="the brain's ACP agent command (brain/run.sh --agent-command; default: its --agent's)")
    ap.add_argument("--idle-wait", type=float, default=900)
    ap.add_argument("--attempts", type=int, default=3)
    ap.add_argument("--talker-ssh")
    ap.add_argument("--out", type=Path, default=bench.BENCH_CACHE / "results")
    ap.add_argument("--python", default=str(bench.CACHE / "venv/bin/python"))
    ap.add_argument("--list", action="store_true")
    args = ap.parse_args()
    args.talker_ssh = args.talker_ssh or urlparse(args.gpu_talker).hostname
    problem = browser_args_problem(args)
    if problem:
        ap.error(problem)
    if args.list:
        for v, (early, facts) in VARIANTS.items():
            print(f"{v:12s} brain-early={early} prefetch-facts={facts}")
        for u, text in UTTERANCES.items():
            print(f"{u:12s} {text!r}")
        return 0
    if args.build_control:
        control = build_control(args)
        print(f"load control {control['decision']}: {control['summary']}")
        for p in control["problems"]:
            print(f"  {p}")
        return 0
    if args.summarize:
        print("exported", *export(args, args.export))
        return 0
    try:
        lock = guard.BenchLock(bench.BENCH_CACHE / "bench.lock", sys.argv).acquire()
    except guard.BenchBusy as e:
        print(f"refusing to start: {e}", file=sys.stderr, flush=True)
        return 2
    try:
        rc = bench_runs(args)
    finally:
        lock.release()
    if rc == EXIT_PROVIDER_LIMIT:
        if args.export:
            print(f"not exported: the bench stopped on the provider's usage limit; resume with the same --stamp "
                  "once it has reset", flush=True)
        return rc
    if rc == EXIT_ACCOUNT_REFUSED:
        if args.export:
            print("not exported: the bench stopped because the provider refused the brain's account; resume with "
                  "the same --stamp on an account it accepts", flush=True)
        return rc
    if args.export:
        print("exported", *export(args, args.export))
    return rc


if __name__ == "__main__":
    sys.exit(main())
