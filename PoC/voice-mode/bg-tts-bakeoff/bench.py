#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian TTS bake-off bench (preregistration.md, approved 2026-12-01 by ZK).

    python3 bench.py run --candidate ID --url URL --out RAW.json --prereg-commit SHA \\
        --lock DIR | --lock-owner-cmd CMD [--go-file F --expect-lock-owner S]  --verify-cmd CMD  --load-cmd CMD  [--gpu-cmd CMD --gpus 0]  \\
        [--reference WAV --reference-text FILE] [--reference-server-path PATH]  [--wav-root DIR]
    python3 bench.py roundtrip RAW.json --stt-url URL --prereg-commit SHA --lock DIR [--out RT.json]
    python3 bench.py export RAW.json... --roundtrip RT.json... [--ratings R.json --key KEY] [--uploads U.json]
    python3 bench.py sheet RAW.json... --out DIR --key KEY
    python3 bench.py ratings FILLED.csv|.md --key KEY --out R.json
    python3 bench.py upload --stage listening|by-model --dest HOST[:PATH] ...

`run` (one candidate): it refuses to start unless
- the gpu lock is held by this track (`bgtts`): a lock directory with an
  owner file `<lock>.owner` whose first word is `bgtts`, or a command that
  prints that owner line (`--lock-owner-cmd`, for a run on another host). For
  drama the lock is the operator's Drama agent's instead: the run needs
  voice-mgr's go file (`--go-file`) and an owner line that still names that
  agent (`--expect-lock-owner`) and not `bgtts` (drama_window_problems). The
  bench never takes or releases a lock;
- pins.json lets the candidate run (pins.run_problems: every sha256 filled) and the weights where they are served verify against it: the
  bench runs the `pins.py verify --json` command it is given (`--verify-cmd`)
  and compares the report with pins.json. For drama the report is read-only:
  unreadable files are recorded and never refuse; a readable mismatch does;
- the pre-registration commit is an ancestor of HEAD and every
  pre-registered file (PREREGISTERED) is unchanged since it (`--dev N` skips
  this check for a development call, which is marked and never exported);
- the corpus is the pre-registered one (corpus.problems).
Then: the server's health reply, 3 unrecorded warm-ups, and the texts one
at a time, in corpus order, each retried once on failure. The seed is SEED +
the synthesis index where the stack takes one. The host's load (`--load-cmd`,
whose output may be /proc/loadavg or uptime's) and, for GPU candidates,
nvidia-smi's per-GPU memory (`--gpu-cmd`, the query below) are recorded at the
start, every 25 syntheses and at the end; both run as given (on this host, or
over ssh), through callables the tests replace. WAVs are written to the WAV
root (default ~/vuc-work.noindex/bg-tts-bakeoff/wavs), each with its sha256,
and never played.

`roundtrip`: each WAV is resampled to 16 kHz mono (afconvert with the
2026-11-26 test's arguments, ../bulgarian/fixture.AFCONVERT_ARGS; ffmpeg to
the same format where afconvert does not exist) and sent to voice-stt with
Whisper large-v3, language=bg and the conductor's Bulgarian glossary prompt
(talker_prompts_bg.BG_STT_HINT + " " + BG_STT_GLOSSARY, the adopted "glossary"
prompt), through the 2026-11-26 test's client (../bulgarian/bg_stt, one
retry). A synthesis with no audio is not sent and scores as empty.

No host names live in this file: URLs, commands and destinations are arguments.
Standard library only.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
for _p in (VOICE / "bulgarian" / "realvoice", VOICE / "bulgarian", VOICE / "latency", VOICE / "conductor"):
    if str(_p) not in sys.path:
        sys.path.append(str(_p))  # after this directory: ../latency has a bench.py of its own

import analysis  # noqa: E402
import corpus  # noqa: E402
import engines  # noqa: E402
import listening  # noqa: E402
import pins as pinsmod  # noqa: E402

SEED = analysis.SEED
TRACK = "bgtts"  # the gpu lock's owner for this bake-off (preregistration.md § Where it runs)
WARMUPS = 3
LOAD_EVERY = 25
WORK = Path(os.environ.get("VUC_BAKEOFF_WORK", Path.home() / "vuc-work.noindex" / "bg-tts-bakeoff"))
GPU_QUERY = "nvidia-smi --query-gpu=index,memory.used,memory.total --format=csv,noheader,nounits"
STT_MODEL = "Systran/faster-whisper-large-v3"  # bg_stt.MODELS["large-v3"]
PREREG_PATH = "PoC/voice-mode/bg-tts-bakeoff/preregistration.md"
REFUSED_EXIT = 4
# The files the pre-registration commit freezes, relative to this directory:
# the design, this harness and what it imports from the earlier tests.
PREREGISTERED = (
    "preregistration.md", "corpus/questions-emotions.tsv", "corpus.py", "pins.json", "pins.py", "engines.py",
    "analysis.py", "listening.py", "bench.py", "reference.py", "check_bakeoff_results.py",
    "servers/serving.py", "servers/memcap/sitecustomize.py", "servers/watchdog.sh", "servers/zonos/server.py", "servers/zonos/Dockerfile", "servers/zonos/requirements.txt",
    "servers/omni-bg/server.py", "servers/omni-bg/Dockerfile", "servers/omni-bg/requirements.txt",
    "servers/higgs/server.py", "servers/higgs/Dockerfile", "servers/higgs/requirements.txt",
    "servers/supertonic/server.py", "servers/supertonic/Dockerfile", "servers/supertonic/requirements.txt",
    "servers/bgtts/server.py", "servers/bgtts/Dockerfile", "servers/bgtts/Dockerfile.dockerignore",
    "../bulgarian/tts.py", "../bulgarian/requirements-tts.txt", "../bulgarian/scoring.py", "../bulgarian/fixture.py", "../bulgarian/bg_stt.py",
    "../bulgarian/corpora/bg-fixture-manifest.json", "../bulgarian/stress/stress-pairs.json",
    "../bulgarian/realvoice/realvoice.py", "../bulgarian/realvoice/sentences.tsv",
    "../bulgarian/realvoice/terms.json", "../latency/stt_prompt_bench.py", "../conductor/talker_prompts_bg.py",
)


def glossary_prompt() -> str:
    """The adopted Bulgarian STT prompt (the real-voice comparison's "glossary" condition)."""
    import talker_prompts_bg  # noqa: PLC0415

    return f"{talker_prompts_bg.BG_STT_HINT} {talker_prompts_bg.BG_STT_GLOSSARY}"


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


# -- refusals -----------------------------------------------------------------------------------

def git(*args: str, root: Path = HERE) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-C", str(root), *args], capture_output=True)


def prereg_problems(sha: str | None, files=PREREGISTERED, root: Path = HERE, at: str | None = None) -> list[str]:
    """The pre-registration commit must be in HEAD's history, and every pre-registered file
    identical to its content at that commit (paths relative to `root`): in the work tree, for a
    run about to start, or at `at`, the HEAD a run recorded, for records checked later. `at`
    must itself be in HEAD's history and contain the pre-registration commit."""
    if not sha:
        return ["no pre-registration commit given"]
    if git("merge-base", "--is-ancestor", sha, "HEAD", root=root).returncode != 0:
        return [f"{sha} is not an ancestor of HEAD (or not a commit)"]
    if at is not None:
        if git("merge-base", "--is-ancestor", at, "HEAD", root=root).returncode != 0:
            return [f"the recorded head {at} is not an ancestor of HEAD (or not a commit)"]
        if git("merge-base", "--is-ancestor", sha, at, root=root).returncode != 0:
            return [f"the recorded head {at[:12]} does not contain the pre-registration commit {sha[:12]}"]
    p = []
    for rel in files:
        shown = git("show", f"{sha}:./{rel}", root=root)
        if shown.returncode != 0:
            p.append(f"{rel} is not in {sha}")
            continue
        if at is not None:
            then = git("show", f"{at}:./{rel}", root=root)
            if then.returncode != 0:
                p.append(f"{rel} is missing from the recorded head {at[:12]}")
            elif then.stdout != shown.stdout:
                p.append(f"{rel} at the recorded head {at[:12]} differs from the pre-registration commit {sha[:12]}")
            continue
        try:
            now = (root / rel).read_bytes()
        except OSError:
            p.append(f"{rel} is missing from the work tree")
            continue
        if now != shown.stdout:
            p.append(f"{rel} changed since the pre-registration commit {sha[:12]}")
    return p


def recorded_prereg_problems(raws: list[dict], sha: str | None, files=PREREGISTERED, root: Path = HERE) -> list[str]:
    """prereg_problems for records made earlier: the frozen files are compared at each run's
    recorded head, not in today's work tree, so later work on shared files (../bulgarian, ...)
    does not void runs that ran the frozen code. Without runs, the work tree is compared."""
    if not raws:
        return prereg_problems(sha, files, root)
    p = []
    for head in sorted({r.get("head") for r in raws if r.get("head")}):
        p += prereg_problems(sha, files, root, at=head)
    p += [f"{r.get('candidate')}: the run recorded no head" for r in raws if not r.get("head")]
    return p


def owner_problems(owner_line: str | None, where: str) -> list[str]:
    if owner_line is None:
        return [f"{where}: cannot tell who holds the gpu lock"]
    if owner_line.split()[:1] != [TRACK]:
        return [f"{where}: the gpu lock is held by {owner_line.strip()!r}, not {TRACK!r}"]
    return []


def lock_problems(lock: Path) -> list[str]:
    """Why this track does not hold the gpu lock at `lock` (empty when it does). Read only."""
    if not lock.is_dir():
        return [f"{lock} does not exist: the gpu lock is not held (voice-mgr says when to take it)"]
    owner = lock.with_name(lock.name + ".owner")
    try:
        return owner_problems(owner.read_text(), str(owner))
    except OSError:
        return owner_problems(None, str(owner))


def drama_window_problems(a, runner) -> tuple[str | None, dict | None, list[str]]:
    """drama's window (preregistration.md § Drama 3): the executor's gpu lock belongs to the operator's
    Drama agent, and the bake-off, a client, never takes it. The run needs voice-mgr's go file, and the
    lock's owner line (printed by --lock-owner-cmd, since the lock lives on the build workstation) must
    still name that agent (--expect-lock-owner, a substring) and not this track.
    Returns (owner line, {"path", "sha256"} of the go file, problems)."""
    p, owner, go = [], None, None
    if not a.go_file:
        p.append("drama runs only with voice-mgr's go: give --go-file PATH")
    elif not Path(a.go_file).is_file():
        p.append(f"--go-file {a.go_file} does not exist")
    else:
        go = {"path": str(Path(a.go_file).resolve()),
              "sha256": hashlib.sha256(Path(a.go_file).read_bytes()).hexdigest()}
    if not a.expect_lock_owner:
        p.append("drama: give --expect-lock-owner (the Drama agent's owner name, as the lock prints it)")
    if not a.lock_owner_cmd:
        p.append("drama: give --lock-owner-cmd (prints the executor's gpu lock owner line)")
    else:
        r = runner(a.lock_owner_cmd)
        owner = (r.stdout or "").strip() if r.returncode == 0 else None
        if not owner:
            p.append("--lock-owner-cmd: the gpu lock is not held (no owner line): the Drama agent's server "
                     "may be down")
        elif owner.split()[:1] == [TRACK]:
            p.append(f"--lock-owner-cmd: the lock is held by {TRACK!r}; during the drama window it is the "
                     "Drama agent's, and the bake-off never takes it")
        elif a.expect_lock_owner and a.expect_lock_owner not in owner:
            p.append(f"--lock-owner-cmd: the lock is held by {owner!r}, not by {a.expect_lock_owner!r}")
    return owner, go, p


VERIFY_TIMEOUT_S = 1800


def run_command(cmd: str, timeout: float = 60) -> subprocess.CompletedProcess:
    """Run a command the operator gave (split like a shell would, never through a shell)."""
    return subprocess.run(shlex.split(cmd), capture_output=True, text=True, timeout=timeout)


def verify_report_problems(report: dict, pins: dict, candidate: str) -> list[str]:
    """Why a `pins.py verify --json` report does not show the pinned weights (empty when it does)."""
    if report.get("candidate") != candidate:
        return [f"the verify report is for {report.get('candidate')!r}, not {candidate!r}"]
    p = [f"verify: {x}" for x in report.get("problems", [])]
    for f in pins["candidates"][candidate]["files"]:
        got = report.get("files", {}).get(f["local"])
        if candidate == "drama":
            want = f.get("sha256") or f.get("hub_lfs_sha256")
            if got not in (None, pinsmod.UNREADABLE) and want and got != want:
                p.append(f"verify: {f['local']} sha256 {got}, pinned {want}")
        elif got != f.get("sha256"):
            p.append(f"verify: {f['local']} sha256 {got}, pinned {f.get('sha256')}")
    return p


# -- probes -------------------------------------------------------------------------------------

def parse_load(text: str) -> float | None:
    """The 1-minute load from /proc/loadavg ("0.52 0.58 ...") or uptime ("load average(s): 0.52, ...")."""
    m = re.search(r"load averages?:\s*([0-9.]+)", text)
    if m:
        return float(m.group(1))
    m = re.match(r"\s*([0-9]+\.[0-9]+)\s", text)
    return float(m.group(1)) if m else None


def parse_nvidia(text: str) -> list[dict]:
    """GPU_QUERY's output: one "index, memory.used, memory.total" line per GPU (MiB)."""
    out = []
    for line in text.strip().splitlines():
        parts = [x.strip() for x in line.split(",")]
        if len(parts) == 3 and all(x.isdigit() for x in parts):
            out.append({"index": int(parts[0]), "memory_used_mib": int(parts[1]), "memory_total_mib": int(parts[2])})
    return out


def command_probe(cmd: str, parse, run=run_command):
    """A probe: runs `cmd`, returns {"at", parsed fields or "error"}; it never raises."""
    def probe() -> dict:
        t = round(time.time(), 3)
        try:
            r = run(cmd)
            if r.returncode != 0:
                return {"at": t, "error": f"exit {r.returncode}: {(r.stderr or '')[:200]}"}
            return {"at": t, **parse(r.stdout)}
        except (OSError, subprocess.TimeoutExpired, ValueError) as e:
            return {"at": t, "error": f"{type(e).__name__}: {e}"[:200]}
    return probe


def load_probe(cmd: str, run=run_command):
    return command_probe(cmd, lambda out: {"load1": parse_load(out), "raw": out.strip()[:200]}, run)


def gpu_probe(cmd: str, run=run_command):
    return command_probe(cmd, lambda out: {"gpus": parse_nvidia(out)}, run)


# -- the run ------------------------------------------------------------------------------------

def synth_once_retry(adapter, text: str, seed: int | None) -> dict:
    """One synthesis, retried once after 2 s when it fails; the second failure is recorded."""
    err = None
    for attempt in (1, 2):
        try:
            r = adapter.synth(text, seed)
            r["attempts"] = attempt
            return r
        except (engines.SynthError, OSError, ValueError) as e:
            err = f"{type(e).__name__}: {str(e)[:300]}"
            if attempt == 1:
                time.sleep(2)
    return {"first_audio_s": None, "total_s": None, "pcm": b"", "rate": None, "streamed": adapter.streaming,
            "http_status": None, "error": err, "attempts": 2}


def run_candidate(adapter, candidate: str, jobs: list[dict], wav_root: Path, seeded: bool, probes: dict,
                  log=print) -> dict:
    """Synthesize every job in order; the raw record (unscored)."""
    out_dir = wav_root / candidate
    out_dir.mkdir(parents=True, exist_ok=True)

    def sample(at: int) -> dict:
        s = {"after_syntheses": at, "load": probes["load"]()}
        if probes.get("gpu"):
            s["gpu"] = probes["gpu"]()
        return s

    rec = {"health": adapter.health(), "warmups": [], "samples": [], "items": []}
    for k in range(WARMUPS):  # not recorded as syntheses: only whether each answered
        w = synth_once_retry(adapter, engines.WARMUP_TEXT, SEED - 1 - k if seeded else None)
        rec["warmups"].append({"ok": not w.get("error") and bool(w["pcm"]), "error": w.get("error")})
    rec["samples"].append(sample(0))
    rec["started"] = round(time.time(), 3)
    for idx, j in enumerate(jobs):
        seed = SEED + idx if seeded else None
        r = synth_once_retry(adapter, j["text"], seed)
        pcm, rate = r.pop("pcm"), r["rate"]
        audio_s = len(pcm) / 2 / rate if pcm and rate else 0.0
        item = {"id": j["id"], "set": j["set"], "text": j["text"], "seed": seed, **r,
                "audio_s": round(audio_s, 4), "rtf": round(r["total_s"] / audio_s, 4) if audio_s else None,
                "wav": None, "sha256": None, "bytes": 0}
        if pcm:
            data = engines.wav_bytes(pcm, rate)
            (out_dir / f"{j['id']}.wav").write_bytes(data)
            item.update(wav=f"{candidate}/{j['id']}.wav", sha256=sha256_bytes(data), bytes=len(data))
        rec["items"].append(item)
        log(f"{candidate} {idx + 1}/{len(jobs)} {j['id']} rtf {item['rtf']} first {item['first_audio_s']}"
            + (f" ERROR {item['error']}" if item.get("error") else ""))
        if (idx + 1) % LOAD_EVERY == 0 and idx + 1 < len(jobs):
            rec["samples"].append(sample(idx + 1))
    rec["samples"].append(sample(len(jobs)))
    rec["finished"] = round(time.time(), 3)
    return rec


def reference_from_args(a) -> engines.Reference | None:
    if not a.reference:
        return None
    text = Path(a.reference_text).read_text(encoding="utf-8").strip() if a.reference_text else None
    if not text:
        raise SystemExit("--reference needs --reference-text FILE (its transcript)")
    return engines.Reference(Path(a.reference), text, a.reference_server_path)


def cmd_run(a, runner=run_command, out=print) -> int:
    pins = pinsmod.load()
    cand = a.candidate
    entry = pins["candidates"][cand]
    gpu = entry["runs_on"].startswith("gpu")
    problems = pinsmod.run_problems(pins, cand) + corpus.problems()
    go_file = None
    if cand == "drama":
        lock_owner, go_file, more = drama_window_problems(a, runner)
        problems += more
    elif a.lock:
        problems += lock_problems(Path(a.lock))
        lock_owner = (Path(a.lock).with_name(Path(a.lock).name + ".owner").read_text().strip()
                      if not lock_problems(Path(a.lock)) else None)
    elif a.lock_owner_cmd:
        r = runner(a.lock_owner_cmd)
        lock_owner = r.stdout.strip() if r.returncode == 0 else None
        problems += owner_problems(lock_owner, "--lock-owner-cmd")
    else:
        problems.append("give --lock DIR or --lock-owner-cmd CMD: the run needs this track's gpu lock")
        lock_owner = None
    if gpu and not a.gpu_cmd:
        problems.append(f"{cand} runs on a GPU: give --gpu-cmd (e.g. '{GPU_QUERY}', over ssh if remote) and --gpus")
    if not a.dev:
        problems += prereg_problems(a.prereg_commit)
    report = None
    if not a.verify_cmd:
        problems.append("give --verify-cmd: a `pins.py verify --candidate ... --json` run where the weights are")
    else:
        # Hashing many GB of weights on a loaded host takes minutes (Drama's 24 GB took over 60 s
        # at load 150), so the verify command gets its own timeout; the probes keep 60 s.
        r = runner(a.verify_cmd, timeout=VERIFY_TIMEOUT_S)
        try:
            report = json.loads(r.stdout)
            problems += verify_report_problems(report, pins, cand)
        except (json.JSONDecodeError, TypeError):
            problems.append(f"--verify-cmd printed no JSON report (exit {r.returncode}): {(r.stderr or '')[:200]}")
    try:
        ref = reference_from_args(a)
        adapter = engines.make(cand, a.url, pins, ref)
    except (ValueError, OSError) as e:
        problems.append(str(e))
    if problems:
        print("refusing to run:\n  " + "\n  ".join(problems), file=sys.stderr)
        return REFUSED_EXIT
    probes = {"load": load_probe(a.load_cmd, runner)}
    if gpu:
        probes["gpu"] = gpu_probe(a.gpu_cmd, runner)
    jobs = corpus.jobs(cand)[: a.dev] if a.dev else corpus.jobs(cand)
    wav_root = Path(a.wav_root) / ("dev" if a.dev else "measured")
    pins_bytes = pinsmod.PINS.read_bytes()
    meta = {"schema": analysis.SCHEMA_RAW, "run_id": uuid.uuid4().hex, "candidate": cand,
            "mode": "development" if a.dev else "measured", "prereg_commit": a.prereg_commit,
            "head": git("rev-parse", "HEAD").stdout.decode().strip(), "pins_sha256": sha256_bytes(pins_bytes),
            "pins_verify": report, "lock_owner": lock_owner, "go_file": go_file, "seed_base": SEED, "seeded": entry["seeded"],
            "gpus": [g for g in (a.gpus or "").split(",") if g] or None, "executor": a.executor,
            "server_port": engines.urlparse(a.url).port,
            "reference": ({"sha256": hashlib.sha256(ref.wav.read_bytes()).hexdigest(), "transcript": ref.transcript,
                           "server_path": ref.server_path} if ref else None),
            "generation": entry.get("generation")}
    rec = run_candidate(adapter, cand, jobs, wav_root, entry["seeded"], probes)
    raw = {**meta, **rec}
    Path(a.out).parent.mkdir(parents=True, exist_ok=True)
    Path(a.out).write_text(json.dumps(raw, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    errors = sum(1 for i in raw["items"] if i.get("error"))
    out(f"wrote {a.out} ({len(raw['items'])} syntheses, {errors} failed; WAVs in {wav_root / cand})")
    return 0


# -- the round trip -----------------------------------------------------------------------------

def to_16k(src: Path, dst: Path, run=subprocess.run) -> str:
    """16 kHz mono PCM16: afconvert as the 2026-11-26 test; ffmpeg (the same format) where it is missing."""
    import fixture  # noqa: PLC0415

    if shutil.which("afconvert"):
        run(["afconvert", *fixture.AFCONVERT_ARGS, str(src), str(dst)], check=True)
        return "afconvert " + " ".join(fixture.AFCONVERT_ARGS)
    run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", str(src), "-ac", "1", "-ar",
         "16000", "-c:a", "pcm_s16le", str(dst)], check=True)
    return "ffmpeg -ac 1 -ar 16000 -c:a pcm_s16le"


def roundtrip(raw: dict, wav_root: Path, stt_url: str, transcribe=None, convert=to_16k, log=print) -> dict:
    """Send every synthesized WAV through voice-stt; the round-trip record."""
    import bg_stt  # noqa: PLC0415  (the 2026-11-26 client: multipart, one retry)

    transcribe = transcribe or bg_stt.request_once_retry
    prompt = glossary_prompt()
    cond = {"model": STT_MODEL, "language": "bg"}
    rec = {"schema": analysis.SCHEMA_RT, "candidate": raw["candidate"], "run_id": raw["run_id"],
           "prereg_commit": raw.get("prereg_commit"), "model": STT_MODEL, "language": "bg", "prompt": prompt,
           "started": round(time.time(), 3), "requests": []}
    with tempfile.TemporaryDirectory(prefix="bakeoff-rt-") as tmp:
        for it in raw["items"]:
            if not it.get("wav"):
                rec["requests"].append({"id": it["id"], "sha256": None, "text": "", "skipped": "no audio"})
                continue
            src = wav_root / it["wav"]
            if hashlib.sha256(src.read_bytes()).hexdigest() != it["sha256"]:
                raise SystemExit(f"{src}: sha256 is not the one the run recorded; refusing")
            dst = Path(tmp) / f"{it['id']}.wav"
            rec["resampler"] = convert(src, dst)
            r = transcribe(stt_url, dst.read_bytes(), cond, prompt)
            rec["requests"].append({"id": it["id"], "sha256": it["sha256"], **r})
            log(f"{raw['candidate']} {it['id']}: {r.get('secs')} s {r.get('text', '')[:60]!r}")
    rec["finished"] = round(time.time(), 3)
    return rec


def cmd_roundtrip(a) -> int:
    import bg_stt  # noqa: PLC0415

    raw = json.loads(Path(a.raw).read_text(encoding="utf-8"))
    problems = lock_problems(Path(a.lock)) + prereg_problems(a.prereg_commit)
    if raw.get("mode") != "measured" or raw.get("prereg_commit") != a.prereg_commit:
        problems.append("the run is not a measured run under this pre-registration commit")
    try:
        if STT_MODEL not in bg_stt.models_listed(a.stt_url):
            problems.append(f"voice-stt does not list {STT_MODEL}")
    except (OSError, ValueError, KeyError) as e:
        problems.append(f"voice-stt does not answer: {type(e).__name__}: {e}")
    if problems:
        print("refusing to run:\n  " + "\n  ".join(problems), file=sys.stderr)
        return REFUSED_EXIT
    rec = roundtrip(raw, Path(a.wav_root) / "measured", a.stt_url)
    out = Path(a.out or Path(a.raw).with_suffix(".roundtrip.json"))
    out.write_text(json.dumps(rec, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {out}")
    return 0


# -- validity and the export --------------------------------------------------------------------

def record_problems(raws: list[dict], rts: list[dict], pins_sha: str, prereg: str | None) -> list[str]:
    """Why these records are not a measured run of the pre-registered design (empty when they are)."""
    p = []
    names = [r.get("candidate") for r in raws]
    if len(names) != len(set(names)):
        p.append(f"more than one run of a candidate: {names}")
    for r in raws:
        c = r.get("candidate")
        if r.get("schema") != analysis.SCHEMA_RAW or r.get("mode") != "measured":
            p.append(f"{c}: not a measured run")
            continue
        if r.get("prereg_commit") != prereg:
            p.append(f"{c}: pre-registration commit {r.get('prereg_commit')} is not the export's {prereg}")
        if r.get("pins_sha256") != pins_sha:
            p.append(f"{c}: run under another pins.json ({str(r.get('pins_sha256'))[:12]})")
        if c not in pinsmod.CANDIDATES:
            p.append(f"{c}: not a pre-registered candidate")
            continue
        want = [(j["id"], j["text"]) for j in corpus.jobs(c)]
        if [(i.get("id"), i.get("text")) for i in r.get("items", [])] != want:
            p.append(f"{c}: the synthesized texts are not corpus.jobs({c!r})")
        if len(r.get("warmups", [])) != WARMUPS:
            p.append(f"{c}: {len(r.get('warmups', []))} warm-ups, pre-registered {WARMUPS}")
        for k, i in enumerate(r.get("items", [])):
            if i.get("seed") != (SEED + k if r.get("seeded") else None):
                p.append(f"{c} {i.get('id')}: seed {i.get('seed')}")
                break
            if i.get("audio_s") and abs(i["rtf"] - i["total_s"] / i["audio_s"]) > 1e-3:
                p.append(f"{c} {i.get('id')}: rtf is not total_s / audio_s")
                break
        if c == "drama" and not ((r.get("go_file") or {}).get("sha256") and r.get("lock_owner")):
            p.append("drama: no go file or lock owner recorded for its window")
        n = len(r.get("items", []))
        want_at = sorted({0, n, *range(LOAD_EVERY, n, LOAD_EVERY)})
        if [s.get("after_syntheses") for s in r.get("samples", [])] != want_at:
            p.append(f"{c}: load samples are not at the start, every {LOAD_EVERY} and the end")
    by_rt = {}
    for t in rts:
        if t.get("candidate") in by_rt:
            p.append(f"more than one round trip of {t.get('candidate')}")
        by_rt[t.get("candidate")] = t
    for r in raws:
        t = by_rt.get(r.get("candidate"))
        if t is None:
            p.append(f"{r.get('candidate')}: no round trip")
            continue
        if t.get("schema") != analysis.SCHEMA_RT or t.get("run_id") != r.get("run_id"):
            p.append(f"{r['candidate']}: the round trip is not of this run")
        if t.get("model") != STT_MODEL or t.get("language") != "bg" or t.get("prompt") != glossary_prompt():
            p.append(f"{r['candidate']}: the round trip is not large-v3, language=bg, the glossary prompt")
        want = {i["id"]: i.get("sha256") for i in r.get("items", [])}
        got = {q.get("id"): q.get("sha256") for q in t.get("requests", [])}
        if got != want or len(t.get("requests", [])) != len(want):
            p.append(f"{r['candidate']}: the round trip did not send each synthesized WAV once, as recorded")
    for c in by_rt:
        if c not in names:
            p.append(f"round trip of {c} without its run")
    return p


def build_export(raws, rts, pins_bytes: bytes, prereg: str, ratings=None, key=None, uploads=None,
                 draws: int = analysis.DRAWS) -> dict:
    pins = json.loads(pins_bytes)
    return {"schema": analysis.SCHEMA_EXPORT, "prereg": {"path": PREREG_PATH, "commit": prereg},
            "pins_sha256": sha256_bytes(pins_bytes), "pins": pins,
            "raw": {"runs": raws, "roundtrips": rts, "ratings": ratings, "listening_key": key},
            "uploads": uploads or [],
            "derived": analysis.derive(raws, rts, pins, ratings, key, draws)}


def _load_json(paths) -> list[dict]:
    return [json.loads(Path(p).read_text(encoding="utf-8")) for p in paths or []]


def cmd_export(a) -> int:
    raws, rts = _load_json(a.raw), _load_json(a.roundtrip)
    prereg = raws[0].get("prereg_commit") if raws else None
    pins_bytes = pinsmod.PINS.read_bytes()
    problems = record_problems(raws, rts, sha256_bytes(pins_bytes), prereg) + recorded_prereg_problems(raws, prereg)
    if problems:
        print("refusing to export:\n  " + "\n  ".join(problems[:40]), file=sys.stderr)
        return REFUSED_EXIT
    ratings = json.loads(Path(a.ratings).read_text()) if a.ratings else None
    key = json.loads(Path(a.key).read_text()) if a.key else None
    uploads = json.loads(Path(a.uploads).read_text()) if a.uploads and Path(a.uploads).exists() else []
    doc = build_export(raws, rts, pins_bytes, prereg, ratings, key, uploads)
    stem = Path(a.out_dir) / f"{a.date or dt.date.today().isoformat()}-bg-tts-bakeoff"
    stem.parent.mkdir(parents=True, exist_ok=True)
    stem.with_suffix(".json").write_text(json.dumps(doc, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    stem.with_suffix(".md").write_text(analysis.render_md(doc), encoding="utf-8")
    print(f"wrote {stem}.json and {stem}.md")
    return 0


# -- listening ----------------------------------------------------------------------------------

def wavs_by_candidate(raws: list[dict], wav_root: Path) -> tuple[dict, dict]:
    """(candidate -> primary text id -> WAV or None, omni-bg's stress-marked id -> WAV or None)."""
    prim, marked = {}, {}
    for r in raws:
        for i in r["items"]:
            p = wav_root / i["wav"] if i.get("wav") else None
            if i["set"] == corpus.SECONDARY_SET:
                marked[i["id"]] = p
            else:
                prim.setdefault(r["candidate"], {})[i["id"]] = p
    return prim, marked


def cmd_sheet(a) -> int:
    raws = _load_json(a.raw)
    bad = [r["candidate"] for r in raws if r.get("mode") != "measured"]
    if bad:
        print(f"refusing: not measured runs: {bad}", file=sys.stderr)
        return REFUSED_EXIT
    prim, marked = wavs_by_candidate(raws, Path(a.wav_root) / "measured")
    key = listening.build_sheet(prim, Path(a.out), Path(a.key), marked or None)
    print(f"{len(key['clips'])} clips and the sheet in {a.out}; the key in {a.key} (keep it apart until rated)")
    return 0


def cmd_ratings(a) -> int:
    ratings, problems = listening.parse_ratings(Path(a.sheet))
    key = json.loads(Path(a.key).read_text(encoding="utf-8"))
    problems += [f"{c}: not a clip of the key" for c in ratings["clips"] if c not in key["clips"]]
    problems += [f"pick {c}: not a clip of the key" for c in ratings["picks"] if c not in key["clips"]]
    if problems:
        print("the sheet has problems:\n  " + "\n  ".join(problems), file=sys.stderr)
        return 1
    Path(a.out).write_text(json.dumps(ratings, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {a.out}; export again with --ratings {a.out} --key {a.key}")
    return 0


def upload_files(stage: str, listen_dir: Path, key_path: Path, raws: list[dict], wav_root: Path):
    """(local file, path under the destination) for one stage of the copy (preregistration.md § Listening)."""
    if stage == "listening":
        return [(p, f"listening/{p.relative_to(listen_dir).as_posix()}") for p in sorted(listen_dir.rglob("*"))
                if p.is_file()]
    files = [(wav_root / i["wav"], f"by-model/{r['candidate']}/{i['id']}.wav") for r in raws for i in r["items"]
             if i.get("wav")]
    return files + [(key_path, f"by-model/{listening.KEY}")]


def cmd_upload(a, runner=None) -> int:
    host, _, path = a.dest.partition(":")
    base = path or listening.LISTEN_DIR
    files = upload_files(a.stage, Path(a.listening_dir), Path(a.key), _load_json(a.raw),
                         Path(a.wav_root) / "measured")
    rec = listening.upload(files, host, base, a.stage,
                           runner or (lambda cmd: subprocess.run(cmd, capture_output=True, text=True)))
    log = Path(a.record)
    old = json.loads(log.read_text()) if log.exists() else []
    log.write_text(json.dumps(old + [rec], indent=1) + "\n", encoding="utf-8")
    print(f"{a.stage}: {len(rec['files'])} files, verified {rec['verified']} (recorded in {log})")
    return 0 if rec["verified"] else 1


# -- command line -------------------------------------------------------------------------------

def parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--candidate", required=True, choices=pinsmod.CANDIDATES)
    r.add_argument("--url", required=True, help="the candidate's server, e.g. http://127.0.0.1:8091 for drama")
    r.add_argument("--out", required=True)
    r.add_argument("--prereg-commit")
    r.add_argument("--lock", help="this track's gpu lock directory (read only)")
    r.add_argument("--lock-owner-cmd", help="a command printing the lock's owner line, for a run on another host")
    r.add_argument("--go-file", help="drama: voice-mgr's go file (must exist; its path and sha256 are recorded)")
    r.add_argument("--expect-lock-owner", help="drama: a substring of the Drama agent's lock owner line")
    r.add_argument("--verify-cmd", help="runs `pins.py verify --candidate ID ... --json` where the weights are")
    r.add_argument("--load-cmd", required=True, help="prints the executor's load: `cat /proc/loadavg` or uptime")
    r.add_argument("--gpu-cmd", help=f"prints `{GPU_QUERY}`'s output")
    r.add_argument("--gpus", help="the GPU indices the candidate uses, comma-separated (recorded)")
    r.add_argument("--executor", help="which executor, in words (no host name), recorded")
    r.add_argument("--reference", help="the Daria reference WAV (reference.py)")
    r.add_argument("--reference-text", help="its transcript, a text file")
    r.add_argument("--reference-server-path", help="drama: the reference WAV's path on its server")
    r.add_argument("--wav-root", default=str(WORK / "wavs"))
    r.add_argument("--dev", type=int, help="a development call of N texts: never exported")
    t = sub.add_parser("roundtrip")
    t.add_argument("raw")
    t.add_argument("--stt-url", required=True)
    t.add_argument("--prereg-commit", required=True)
    t.add_argument("--lock", required=True, help="the speech executor's gpu lock directory (voice-stt shares it)")
    t.add_argument("--wav-root", default=str(WORK / "wavs"))
    t.add_argument("--out")
    e = sub.add_parser("export")
    e.add_argument("raw", nargs="+")
    e.add_argument("--roundtrip", nargs="+", required=True)
    e.add_argument("--ratings")
    e.add_argument("--key")
    e.add_argument("--uploads", default=str(WORK / "uploads.json"))
    e.add_argument("--out-dir", default=str(HERE / "results"))
    e.add_argument("--date")
    s = sub.add_parser("sheet")
    s.add_argument("raw", nargs="+")
    s.add_argument("--out", default=str(WORK / "listening"))
    s.add_argument("--key", default=str(WORK / listening.KEY))
    s.add_argument("--wav-root", default=str(WORK / "wavs"))
    g = sub.add_parser("ratings")
    g.add_argument("sheet")
    g.add_argument("--key", default=str(WORK / listening.KEY))
    g.add_argument("--out", default=str(WORK / "ratings.json"))
    u = sub.add_parser("upload")
    u.add_argument("--stage", required=True, choices=["listening", "by-model"])
    u.add_argument("--dest", required=True, help=f"HOST[:PATH], PATH defaulting to {listening.LISTEN_DIR}")
    u.add_argument("--raw", nargs="*", default=[])
    u.add_argument("--listening-dir", default=str(WORK / "listening"))
    u.add_argument("--key", default=str(WORK / listening.KEY))
    u.add_argument("--wav-root", default=str(WORK / "wavs"))
    u.add_argument("--record", default=str(WORK / "uploads.json"))
    return ap


def main(argv=None) -> int:
    a = parser().parse_args(argv)
    return {"run": cmd_run, "roundtrip": cmd_roundtrip, "export": cmd_export, "sheet": cmd_sheet,
            "ratings": cmd_ratings, "upload": cmd_upload}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
