# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The brain's answer spoken on a browser voice path (VMP-M11; README.md
"Brain: first useful event", `brain_bench.py --browser SERVICE`): one run of
the brain bench with a provider's web voice mode as the talker.

The question's WAV is fed to the provider's voice mode by the browser voice
backend's driver (electron-app/scripts/browser-voice-turn.ts: Chromium's fake
microphone, the in-page output tap; browser_bench.py measures the same turn
without a brain), and this module plays the conductor's part for the brain
(specs/Voice-Channel.md, "Real-Time Manager Call Orchestration"):

- It asks the brain at the true end of speech, which the driver reports live
  (`--events-stdout`): one request over the brain protocol (the conductor's
  BrainClient, POST /v1/brain/events), sent at once, as the conductor's
  `--brain-early` sends one, recorded as the conductor records its requests.
  This path has no speech recognition of ours, so the request carries the
  question's own words (brain_bench.UTTERANCES), as a final transcript: the
  words a perfect recogniser would give at the end of speech.
- It hands the brain's note to the driver (`--brain-note-stdin`) in the
  conductor's NOTE_TEMPLATE (../conductor/notes.py), on one line (`typed_note`:
  a newline would send part of it early), and the driver types it into the
  same voice conversation through the side channel (side-channel.ts: Grok's
  voice-mode text box, ChatGPT voice mode's "Type" box) once the page's reply
  has started and its output has been quiet for the conductor's grace
  (NOTE_GRACE_SECS; the conductor's `--note-grace`), so the note never lands
  on the reply (Voice-Channel.md, "Manager Thinking Assistant Contract").
  A provider refusal (brain.turn_refusal) is never typed: the run failed.
- It writes the run's report in the conductor's report shape
  (`utterances[0]` with the true end of speech and `from_true_end`, and
  `brain_requests`), so brain_bench.measure reads it unchanged, with the
  driver's report beside it (`browser`). The stages keep the conductor's
  names where they mean the same: `audible_playback` (the first audible
  reply), `brain_sent`, `brain_first_note`, `brain_done`, `note_injected`
  (the note handed to the side channel), `note_audible` (the first audible window after the note
  was sent); `note_sent` (Enter) is the browser's own, and the reply's last
  audible window and the microphone's are the browser bench's.

`browser_reasons` says why such a run does not count; the bench applies it
to every browser run and check_brain_results.py re-applies it to an export.

Standard library only at import time (check_brain_results.py imports it);
running a turn needs the conductor's venv (aiohttp, for BrainClient).
"""

# cspell:ignore utts

from __future__ import annotations

import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace

import browser_bench

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "brain"))
sys.path.insert(0, str(HERE.parent / "conductor"))
from brain import turn_refusal  # noqa: E402
from notes import NOTE_TEMPLATE  # noqa: E402

# The conductor's --note-grace (scheduler.NoteScheduler): the page's output
# quiet this long before the note is typed.
NOTE_GRACE_SECS = 0.6
# The brain's request leaves at the true end of speech; it may be this late
# (the time the bench's thread takes to wake and send), never early.
ASK_TOLERANCE_SECS = 0.1
# The live true end of speech the brain was asked at, against the one the
# driver's report computes afterwards from the same tap windows.
LIVE_END_TOLERANCE_SECS = 0.01
# The local test page's answer to a typed message (functional runs only).
LOCAL_NOTE_REPLY = "This is the local test page answering the agent's note."
LOCAL_NOTE_REPLY_DELAY_MS = 300
# The manager's name in the brain protocol (the conductor's --name default).
MANAGER_NAME = "Harbor"


# The services a brain run may talk through: the providers the operator's
# runs cover (Q11, decided 2026-11-18 by Zahary Karadjov: ChatGPT and Grok;
# Gemini in the browser is recorded as not measurable, O1) and the local test
# page for functional runs.
SERVICES = ("local-test", "chatgpt", "grok")


def talker_spec(service: str) -> str:
    """The talker a browser run declares (guard.BROWSER_TALKERS)."""
    return f"browser-{service}"


def kind_of(service: str) -> str:
    """browser_bench's kind of a run on `service`: the local test page's runs
    are functional, a provider's are measurements."""
    return browser_bench.kind_of(service)


def typed_note(note: str) -> str:
    """What the driver types for the brain's `note`: the conductor's
    NOTE_TEMPLATE, its whitespace (the template's newline, and any in the
    note) folded to single spaces, since Enter in the composer sends."""
    return " ".join(NOTE_TEMPLATE.format(note=note).split())


def note_to_type(note: str | None) -> str | None:
    """The text to type for a brain request's final note, or None: no note, or
    a provider refusal (brain.turn_refusal), which is not a finding."""
    note = (note or "").strip()
    if not note or turn_refusal(note):
        return None
    return typed_note(note)


def local_note_reply_wav() -> Path:
    p = browser_bench.CACHE / "local-note-reply.wav"
    browser_bench.make_wav(p, LOCAL_NOTE_REPLY)
    return p


def driver_argv(args, wav: Path, run_dir: Path) -> list[str]:
    """The browser driver's command line for one run: browser_bench's, with
    the live events and the note on stdin."""
    service = args.browser
    turn_args = SimpleNamespace(service=service, reply_timeout=args.reply_timeout,
                                browser_profile=getattr(args, "browser_profile", None),
                                profile_dir=getattr(args, "profile_dir", None), copy_profile=False,
                                headed=False, chrome=getattr(args, "chrome", False))
    argv = browser_bench.driver_argv(turn_args, wav, run_dir)
    argv += ["--events-stdout", "--brain-note-stdin", "--note-grace-ms", str(int(NOTE_GRACE_SECS * 1000)),
             "--note-wait-ms", str(int(args.max_wait * 1000)), "--note-reply-wait-ms",
             str(int(args.note_reply_wait * 1000))]
    if service == "local-test":
        argv += ["--note-reply-wav", str(local_note_reply_wav()), "--note-reply-delay-ms",
                 str(LOCAL_NOTE_REPLY_DELAY_MS), "--note-reply-text", LOCAL_NOTE_REPLY]
    return argv


class Asker:
    """The conductor's part for the brain in one run: ask at the true end of
    speech, record the request as the conductor does (conductor.py `_ask`),
    and hand the note to the driver's stdin (or null)."""

    def __init__(self, brain_url: str, question: str, stdin):
        self.brain_url = brain_url
        self.question = question
        self.stdin = stdin
        self.request: dict | None = None
        self.typed: str | None = None
        self.error: str | None = None
        self.live_true_end: float | None = None
        self._thread: threading.Thread | None = None
        self._lock = threading.Lock()

    def on_true_end(self, at: float) -> None:
        """The driver's live true end of speech (epoch s): ask the brain then, once."""
        with self._lock:
            if self._thread is not None:
                return
            self.live_true_end = at
            self._thread = threading.Thread(target=self._run, args=(at,), daemon=True)
            self._thread.start()

    def _run(self, at: float) -> None:
        delay = at - time.time()
        if delay > 0:
            time.sleep(delay)
        note = None
        try:
            note = self._ask()
        except Exception as e:  # recorded; the driver then types nothing
            self.error = f"{type(e).__name__}: {e}"
        self.typed = note_to_type(note)
        self.give(self.typed)

    def _ask(self) -> str | None:
        import asyncio

        from brain_client import BrainClient

        events = [{"type": "conversation_start"}, {"type": "user", "text": self.question}]
        rid = f"browser-{os.getpid()}-1"
        request = {"id": rid, "sent": None, "turns": [1], "early": True, "amends": None, "change": None,
                   "events": events, "stream": []}
        self.request = request

        def first(t):
            request["first"] = t

        def on_event(event, t):
            request["stream"].append({"event": event.get("event"), "t": t, "server_t": event.get("t"),
                                      **{k: event[k] for k in ("tool", "kind", "status", "note", "amends")
                                         if k in event}})
            if event.get("event") == "note" and event.get("note") and "first_note" not in request:
                request["first_note"] = t

        async def send():
            client = BrainClient(self.brain_url, MANAGER_NAME)
            try:
                request["sent"] = time.time()
                return await client.send(events, on_first=first, on_event=on_event, request_id=rid)
            finally:
                await client.close()

        try:
            body = asyncio.run(send())
        except Exception:
            request["done"] = time.time()
            request["status"] = "failed"
            request["note"] = None
            raise
        request["done"] = time.time()
        request["status"] = body.get("status")
        request["note"] = body.get("note")
        request["server_elapsed"] = body.get("elapsed")
        return body.get("note")

    def give(self, typed: str | None) -> None:
        """One line on the driver's stdin, then its end (a driver that has
        already exited is not an error here: its report says what it did)."""
        try:
            self.stdin.write(json.dumps({"note": typed}) + "\n")
            self.stdin.flush()
            self.stdin.close()
        except (OSError, ValueError):
            pass

    def join(self, timeout: float) -> None:
        if self._thread is not None:
            self._thread.join(timeout)


def run_turn(args, name: str, question: str, wav: Path, brain_url: str, report: Path, env: dict) -> int | str:
    """One browser run against a started brain: drive the page, ask the brain
    and type its note (the module docstring); write the conductor-shaped
    report to `report` and return the driver's exit status ("timeout" when it
    had to be stopped)."""
    run_dir = report.with_suffix(".browser")
    run_dir.mkdir(parents=True, exist_ok=True)
    argv = driver_argv(args, wav, run_dir)
    with open(run_dir / "driver.log", "w") as log:
        proc = subprocess.Popen(argv, cwd=browser_bench.REPO, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=log, text=True, env=env, start_new_session=True)
        asker = Asker(brain_url, question, proc.stdin)

        def read_events():
            for line in proc.stdout:
                try:
                    event = json.loads(line)
                except ValueError:
                    continue
                if event.get("event") == "true_speech_end" and isinstance(event.get("at"), (int, float)):
                    asker.on_true_end(event["at"])

        reader = threading.Thread(target=read_events, daemon=True)
        reader.start()
        budget = args.reply_timeout + args.max_wait + args.note_reply_wait + 180
        try:
            rc = proc.wait(timeout=budget)
        except subprocess.TimeoutExpired:
            stop_process_group(proc)
            rc = "timeout"
        if asker.live_true_end is None:
            asker.give(None)  # never asked: the driver failed before the speech reached the page
        reader.join(10)
    # The brain's request finishes once the brain answers or is stopped
    # (brain_bench stops it after the run); wait a little for its record.
    asker.join(5)
    try:
        turn = json.loads((run_dir / "report.json").read_text())
    except (OSError, ValueError) as e:
        turn = {"ok": False, "problems": [f"no driver report: {e}"]}
    report.write_text(json.dumps(conductor_report(args.browser, question, turn, rc, asker), indent=1, default=str))
    if not getattr(args, "keep_wav", False):
        for w in run_dir.glob("*.wav"):
            w.unlink()
    return rc


def stop_process_group(proc) -> None:
    """Stop the driver and its browser (its own process group, started by us)."""
    import signal

    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(proc.pid, sig)
            proc.wait(timeout=20)
            return
        except ProcessLookupError:
            return
        except subprocess.TimeoutExpired:
            continue


def conductor_report(service: str, question: str, turn: dict, rc, asker: Asker) -> dict:
    """The run's report in the conductor's shape (the module docstring)."""
    stages = turn.get("stages") or {}
    fe = turn.get("from_true_end") or {}
    eos = stages.get("true_speech_end")
    req = asker.request

    def rel(t):
        return None if t is None or eos is None else round(t - eos, 4)

    utterances = []
    if isinstance(eos, (int, float)):
        utterances.append({
            "utt": 1, "true_speech_end": eos, "transcript": question, "early": None,
            "from_true_end": {
                "input_last_audible": fe.get("input_last_audible"),
                "audible_playback": fe.get("reply_first_audible"),
                "reply_first_audible": fe.get("reply_first_audible"),
                "reply_last_audible": fe.get("reply_last_audible"),
                "brain_sent": rel((req or {}).get("sent")), "brain_first_event": rel((req or {}).get("first")),
                "brain_first_note": rel((req or {}).get("first_note")), "brain_done": rel((req or {}).get("done")),
                "note_injected": fe.get("note_injected"), "note_sent": fe.get("note_sent"),
                "note_audible": fe.get("note_first_audible"), "note_last_audible": fe.get("note_last_audible"),
            }})
    return {
        "meta": {"talker": talker_spec(service), "talker_clients_max": None, "feed_lag_max": None},
        "utterances": utterances,
        "brain_requests": [req] if req and req.get("sent") is not None else [],
        "browser": {
            "service": service, "rc": rc, "live_true_end": asker.live_true_end, "typed": asker.typed,
            "brain_error": asker.error, "turn": dict(browser_bench.compact(turn), brain_note=turn.get("brain_note")),
        },
    }


def browser_reasons(data: dict, service: str) -> list[str]:
    """Why a browser run (`data`: conductor_report's, or an export's run with
    its `utterance`, `brain_requests` and `browser`) does not count, besides
    the hosts (guard) and the brain (brain_bench.measurement_reasons). A
    brain with no note, or a wrong one, is a result; a note that was not
    delivered as the conductor would deliver it is not."""
    b = data.get("browser")
    if not isinstance(b, dict):
        return ["no browser record"]
    if b.get("service") != service:
        return [f"a browser run on {b.get('service')}, checked as {service}"]
    turn = b.get("turn") or {}
    out = [f"browser: {r}" for r in browser_bench.turn_reasons(kind_of(service), dict(turn, rc=b.get("rc")))]
    eos = (turn.get("stages") or {}).get("true_speech_end")
    live = b.get("live_true_end")
    if not isinstance(live, (int, float)) or not isinstance(eos, (int, float)):
        out.append("the brain was not asked at the true end of speech (the driver reported none live)")
    elif abs(live - eos) > LIVE_END_TOLERANCE_SECS:
        out.append(f"the live true end of speech the brain was asked at is {live - eos:+.3f} s off the report's")
    requests = data.get("brain_requests") or []
    if len(requests) != 1:
        out.append(f"{len(requests)} brain requests, one expected")
        return out
    req = requests[0]
    if isinstance(eos, (int, float)) and isinstance(req.get("sent"), (int, float)):
        late = req["sent"] - eos
        if not -LIVE_END_TOLERANCE_SECS <= late <= ASK_TOLERANCE_SECS:
            out.append(f"the brain was asked {late:+.3f} s from the true end of speech, not at it "
                       f"(within {ASK_TOLERANCE_SECS} s)")
    want = note_to_type(req.get("note"))
    note = turn.get("brain_note") or {}
    if b.get("typed") != want:
        out.append("the note handed to the browser is not the brain's note in the conductor's template")
    if want is None:
        if note.get("text") is not None:
            out.append("a note was typed although the brain gave none to type (or a refusal)")
        return out
    if note.get("text") != want:
        out.append(f"the note was not typed ({note.get('not_typed') or 'another text was'})")
        return out
    sc = note.get("side_channel") or {}
    fe = (turn.get("from_true_end") or {})
    if not (sc.get("voice_active_before") and sc.get("voice_active_after")):
        out.append("the note was not typed into the live voice conversation (voice mode off before or after)")
    if not (sc.get("in_conversation") is True
            or (sc.get("in_conversation") is None and sc.get("transcript_shown") is False)):
        out.append("the typed note did not join the voice conversation")
    if not sc.get("answered_audibly") or not isinstance(fe.get("note_first_audible"), (int, float)):
        out.append("the page did not answer the note aloud")
    if note.get("audible_while_typing") is not False:
        out.append("the page played audio while the note was typed: its answer cannot be told from the reply")
    first, injected = fe.get("reply_first_audible"), fe.get("note_injected")
    if not (isinstance(first, (int, float)) and isinstance(injected, (int, float)) and injected > first):
        out.append("the note was typed before the page's reply to the speech")
    quiet, at = note.get("quiet_since"), note.get("injected_at")
    if not (isinstance(quiet, (int, float)) and isinstance(at, (int, float))
            and at - quiet >= NOTE_GRACE_SECS - 0.005):
        out.append(f"the note was typed without {NOTE_GRACE_SECS} s of quiet after the reply")
    return out
