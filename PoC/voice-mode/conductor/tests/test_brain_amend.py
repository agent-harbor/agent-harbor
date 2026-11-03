# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""brain_events_amend_on_final_transcript: an early (stable partial) brain
request is confirmed, amended or cancelled when the final transcript arrives
(README.md "Early partials"; transcripts.py has the rules).

What is real: the Conductor (stability rule, the final-transcript
comparison, holding, withdrawing and scheduling notes), BrainClient over
HTTP with streamed NDJSON events, brain.py itself as a separate process (its
HTTP handler, Brain.submit / cancel, the Request states, AcpAgent's
session/prompt and session/cancel over stdio), and the fake talker over a
real WebSocket, which speaks the notes it is given.

Doubles, and why each is justified:
- fake_acp_agent.py replaces Claude Code behind claude-agent-acp. It speaks
  the same ACP over stdio, so brain.py's real AcpAgent drives it, including
  session/cancel. A real Claude Code session needs the user's subscription,
  takes seconds to tens of seconds per turn, answers in its own words and
  could not be held mid-turn on cue, so it could not show deterministically
  that a request still running is stopped, nor which prompt the brain sent.
  The scripted agent answers per question and can hold an answer until the
  test releases it (a gate file).
- ScriptedSTT returns the scripted partial while the turn is open and the
  scripted final once it has ended, and can hold the final until the test
  releases it: the cases differ only in what the recognizer heard and in
  which of the brain's answer and the final transcript comes first.
- ScriptedDetector (test_conductor.py) places the turn's start and end at
  exact frames instead of Silero VAD + Smart Turn.
- fake_talker.py (test_realtime.Server) stands in for the GPU talker, as in
  test_conductor.py.

Each test writes the brain's and the scripted agent's logs under its
tmp_path; a failing assertion names them.
"""

import asyncio
import io
import json
import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

from audio_io import FRAME_BYTES, ClockOutput
from brain_client import BrainClient
from conductor import Conductor, parse_args
from talkers import RealtimeTalker
from test_conductor import ScriptedDetector, until
from test_realtime import Server
from timeline import Timeline

HERE = Path(__file__).resolve().parent
BRAIN = HERE.parents[1] / "brain" / "brain.py"
FAKE_AGENT = HERE / "fake_acp_agent.py"

PLATFORM = "NOTE: The platform repo is on the dev branch."
INFRA = "NOTE: The infra repo is on the live branch."
RIGHT_NOW = "NOTE: Right now the platform repo is on the dev branch."


class ScriptedSTT:
    """The partial while the detector's turn is open, the final after it ends
    (held until `final_release` is set when `hold_final`)."""

    def __init__(self, detector, partial, final, hold_final=False):
        self.detector, self.partial, self.final = detector, partial, final
        self.final_release = asyncio.Event()
        if not hold_final:
            self.final_release.set()
        self.final_calls = 0

    async def transcribe(self, pcm):
        if self.detector.turn_open:
            await asyncio.sleep(0.01)
            return self.partial
        self.final_calls += 1
        await self.final_release.wait()
        return self.final


class BrainProcess:
    """brain.py on a free port, driving fake_acp_agent.py with `rules`."""

    def __init__(self, tmp, rules):
        self.tmp = tmp
        self.gates = tmp / "gates"
        self.gates.mkdir()
        self.agent_log = tmp / "agent.jsonl"
        self.brain_log = tmp / "brain.log"
        script = tmp / "script.json"
        script.write_text(json.dumps({"rules": rules, "default": "NOTHING"}))
        port_file = tmp / "port"
        env = dict(os.environ, FAKE_ACP_SCRIPT=str(script), FAKE_ACP_GATES=str(self.gates),
                   FAKE_ACP_LOG=str(self.agent_log))
        (tmp / "workspace").mkdir()
        self.log_file = open(self.brain_log, "w")
        self.proc = subprocess.Popen(
            [sys.executable, str(BRAIN), "--responder", "none", "--port", "0", "--port-file", str(port_file),
             "--cwd", str(tmp / "workspace"), "--agent-command", f"{sys.executable} {FAKE_AGENT}"],
            cwd=BRAIN.parent, env=env, stdout=self.log_file, stderr=subprocess.STDOUT)
        deadline = time.time() + 30
        while not port_file.exists():
            if self.proc.poll() is not None or time.time() > deadline:
                raise AssertionError(f"brain.py did not start; log: {self.brain_log}")
            time.sleep(0.05)
        self.url = f"http://127.0.0.1:{port_file.read_text()}"

    def release(self, gate):
        (self.gates / gate).touch()

    def agent_events(self, kind=None):
        if not self.agent_log.exists():
            return []
        events = [json.loads(line) for line in self.agent_log.read_text().splitlines() if line.strip()]
        return [e for e in events if kind is None or e["event"] == kind]

    def thinker_prompts(self):
        return [e["text"] for e in self.agent_events("prompt") if "Ready." not in e["text"]]

    def trace(self):
        with urllib.request.urlopen(self.url + "/v1/brain/trace", timeout=10) as r:
            return json.loads(r.read())["requests"]

    def post(self, path, body):
        req = urllib.request.Request(self.url + path, data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=30) as r:
            return json.loads(r.read())

    def where(self):
        return f"(brain log {self.brain_log}, agent log {self.agent_log})"

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.log_file.close()


@pytest.fixture
def brain_process(tmp_path):
    procs = []

    def start(rules):
        p = BrainProcess(tmp_path, rules)
        procs.append(p)
        return p

    yield start
    for p in procs:
        p.stop()


async def converse_early(brain, partial, final, hold_final=False, after_end=None):
    """One user turn (frames 0-60) with partials every 0.2 s and --brain-early,
    against the real brain process; then silence until the conductor settles.
    after_end(c, stt): awaited right after the turn ends (frame 61), while the
    final transcript is held if hold_final."""
    detector = ScriptedDetector({0: "start", 60: "end"})
    stt = ScriptedSTT(detector, partial, final, hold_final=hold_final)
    client = BrainClient(brain.url, "Harbor")
    async with Server("subset") as server:
        server.args.speed = 20.0
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        tl = Timeline(out=io.StringIO())
        args = parse_args(["--input-wav", "x.wav", "--note-grace", "0.3", "--brain-wait-talker", "1.0",
                           "--stt-partials", "0.2", "--brain-early"])
        c = Conductor(args, talker, stt, client, tl, detector)
        clock = ClockOutput(c.player)
        clock.start()
        tasks = [asyncio.create_task(c.talker_loop()), asyncio.create_task(c.brain_loop()),
                 asyncio.create_task(c.ticker())]
        silence = bytes(FRAME_BYTES)
        try:
            for i in range(62):
                if i == 59:
                    # The scenario's premise: the stable partial went to the brain before the turn ended.
                    await until(lambda: 1 in c.early_req, "the stable partial was sent to the brain early")
                if i == 61 and after_end is not None:
                    await after_end(c, stt)
                await c.on_frame(silence)
                await asyncio.sleep(0.02)
            for _ in range(1500):
                if c.settled() and not c.tasks:
                    break
                await c.on_frame(silence)
                await asyncio.sleep(0.02)
        finally:
            clock.stop()
            for t in tasks:
                t.cancel()
            await talker.close()
            await client.close()
    return c, [what for _, what in tl.events]


def spoken_notes(c):
    return [r["text"] for r in c.responses.values() if r["kind"] == "note"]


def user_requests(c):
    return [r for r in c.brain_requests if any(e["type"] == "user" for e in r["events"])]


async def test_final_equal_to_the_partial_keeps_the_early_answer(brain_process):
    brain = brain_process([{"match": "platform", "reply": PLATFORM}])
    q = "Which branch is the platform repo on?"
    c, lines = await converse_early(brain, q, q)
    where = brain.where()
    assert c.turns[1].get("early_confirmed"), where
    assert [r["early"] for r in user_requests(c)] == [True], (user_requests(c), where)
    assert not any(r.get("amends") for r in c.brain_requests), where
    assert len(brain.thinker_prompts()) == 1 and brain.agent_events("cancel") == [], where
    # The early answer is the one spoken.
    assert len(spoken_notes(c)) == 1 and "dev branch" in spoken_notes(c)[0], (spoken_notes(c), lines, where)
    early = c.brain_requests[0]
    assert early["status"] == "completed" and early.get("first_note"), (early, where)
    assert [e["event"] for e in early["stream"]] == ["accepted", "working", "working", "note", "done"], where


async def test_a_minor_normalization_difference_is_not_an_amend(brain_process):
    brain = brain_process([{"match": "platform", "reply": PLATFORM}])
    c, lines = await converse_early(brain, "Which branch is the platform repo on?",
                                    "Um, which branch is the plat-form repo on")
    where = brain.where()
    assert c.turns[1].get("early_confirmed"), (lines, where)
    assert not any(r.get("amends") for r in c.brain_requests), where
    assert len(brain.thinker_prompts()) == 1 and brain.agent_events("cancel") == [], where
    assert len(spoken_notes(c)) == 1 and "dev branch" in spoken_notes(c)[0], (spoken_notes(c), where)


async def test_a_different_final_cancels_the_running_request_and_restarts(brain_process):
    # The answer to the misheard partial is held by its gate (never released): the
    # brain must stop that turn, not queue the correction behind it.
    brain = brain_process([{"match": "infra", "reply": INFRA},
                           {"match": "platform", "reply": PLATFORM, "gate": "platform"}])

    async def early_running(c, stt):
        await until(lambda: any("partial transcript" in p for p in brain.thinker_prompts()),
                    "the brain's agent is working on the partial")
        stt.final_release.set()

    c, lines = await converse_early(brain, "Which branch is the platform repo on?",
                                    "Which branch is the infra repo on?", hold_final=True, after_end=early_running)
    where = brain.where()
    early, amend = user_requests(c)
    assert early["early"] and early.get("superseded") and early["status"] == "superseded", (early, where)
    assert early.get("note") is None and "first_note" not in early, where
    assert amend["amends"] == early["id"] and amend["change"] == "differs", (amend, where)
    assert amend.get("amended_state") == "running" and amend["status"] == "completed", (amend, where)
    # The brain stopped the running turn (session/cancel) and the agent ended it cancelled.
    assert len(brain.agent_events("cancel")) == 1, where
    results = brain.agent_events("result")
    assert [r["stop_reason"] for r in results[1:]] == ["cancelled", "end_turn"], (results, where)
    # It was told the partial was wrong and its work dropped.
    prompt = brain.thinker_prompts()[-1]
    assert 'the partial "Which branch is the platform repo on?" was wrong' in prompt, (prompt, where)
    assert "drop it and answer the final words" in prompt, (prompt, where)
    # No stale answer: only the infra note was spoken.
    notes = spoken_notes(c)
    assert len(notes) == 1 and "live branch" in notes[0], (notes, lines, where)
    assert not any("dev branch" in line for line in lines if line.startswith("note injected")), where
    assert c.report({})["utterances"][0]["absolute"]["brain_first_note"] == amend["first_note"], where


async def test_a_final_that_goes_on_amends_the_running_request(brain_process):
    brain = brain_process([{"match": "right now", "reply": RIGHT_NOW},
                           {"match": "platform", "reply": PLATFORM, "gate": "platform"}])

    async def early_running(c, stt):
        await until(lambda: any("partial transcript" in p for p in brain.thinker_prompts()),
                    "the brain's agent is working on the partial")
        stt.final_release.set()

    c, lines = await converse_early(brain, "Which branch is the platform repo",
                                    "Which branch is the platform repo on right now?", hold_final=True,
                                    after_end=early_running)
    where = brain.where()
    early, amend = user_requests(c)
    assert early["status"] == "superseded" and amend["change"] == "extends", (early, amend, where)
    assert len(brain.agent_events("cancel")) == 1, where
    prompt = brain.thinker_prompts()[-1]
    assert 'they went on after the partial "Which branch is the platform repo"' in prompt, (prompt, where)
    assert "reuse what you already found" in prompt, (prompt, where)
    notes = spoken_notes(c)
    assert len(notes) == 1 and "Right now" in notes[0], (notes, where)


async def test_a_cancel_after_the_brain_answered_withdraws_the_answer(brain_process):
    # The brain answers the misheard partial before the final transcript arrives.
    brain = brain_process([{"match": "infra", "reply": INFRA}, {"match": "platform", "reply": PLATFORM}])
    held = []

    async def answered(c, stt):
        await until(lambda: c.early_req[1].get("held_note"), "the brain answered the partial")
        held.append(c.early_req[1]["held_note"])
        # The answer waits for the final transcript; it is not with the talker.
        assert c.scheduler.pending == []
        stt.final_release.set()

    c, lines = await converse_early(brain, "Which branch is the platform repo on?",
                                    "Which branch is the infra repo on?", hold_final=True, after_end=answered)
    where = brain.where()
    assert held and "dev branch" in held[0], where
    early, amend = user_requests(c)
    assert early["status"] == "completed" and early.get("withdrawn") == held[0], (early, where)
    # The amend arrived after the brain had answered: nothing was running, nothing cancelled.
    assert amend.get("amended_state") == "completed" and brain.agent_events("cancel") == [], (amend, where)
    prompt = brain.thinker_prompts()[-1]
    assert "was withdrawn before the user heard it" in prompt and "was wrong" in prompt, (prompt, where)
    assert "Your work on the partial" not in prompt, where
    notes = spoken_notes(c)
    assert len(notes) == 1 and "live branch" in notes[0], (notes, lines, where)
    # A cancel for the request that already answered reports it finished and stops nothing.
    assert brain.post("/v1/brain/cancel", {"id": early["id"]}) == {"id": early["id"], "state": "completed",
                                                                   "cancelled": False}, where


async def test_cancel_stops_a_running_request_and_the_session_goes_on(brain_process):
    brain = brain_process([{"match": "infra", "reply": INFRA},
                           {"match": "platform", "reply": PLATFORM, "gate": "platform"}])
    client = BrainClient(brain.url, "Harbor")
    try:
        events = []
        ask = asyncio.create_task(client.send([{"type": "user", "text": "Which branch is the platform repo on?"}],
                                              on_event=lambda e, t: events.append(e), request_id="r1"))
        await until(lambda: any(e["event"] == "working" for e in events), "the request is running")
        assert await client.cancel("r1") == {"id": "r1", "state": "cancelled", "cancelled": True}
        done = await asyncio.wait_for(ask, 30)
        assert done["status"] == "cancelled" and done["note"] is None, (done, brain.where())
        assert not any(e["event"] == "note" for e in events), brain.where()
        # The session is free again: the next request is answered.
        done = await client.send([{"type": "user", "text": "Which branch is the infra repo on?"}], request_id="r2")
        assert done["status"] == "completed" and "live branch" in done["note"], (done, brain.where())
        assert await client.cancel("nope") == {"id": "nope", "state": "unknown", "cancelled": False}
        # The trace records the cancel, both turns and a breakdown from their timestamps.
        trace = {r["id"]: r for r in brain.trace()}
        assert trace["r1"]["state"] == "cancelled" and trace["r2"]["state"] == "completed", brain.where()
        whats = [e["what"] for e in trace["r1"]["turn"]["trace"]]
        assert "cancel_sent" in whats and trace["r1"]["turn"]["stop_reason"] == "cancelled", (whats, brain.where())
        b = trace["r2"]["breakdown"]
        assert b["wall"] >= 0 and len(b["tools"]) == 1 and b["tools"][0]["status"] == "completed", b
        assert b["model_secs"] is None, b  # no telemetry receiver (--trace) in this test
    finally:
        await client.close()


async def test_the_brain_offers_claude_code_neither_the_shell_nor_editing_tools(brain_process):
    # Read-only by default: session/new asks claude-agent-acp not to offer them.
    brain = brain_process([])
    sessions = brain.agent_events("session_new")
    assert sessions and sessions[0]["meta"] == {"claudeCode": {"options": {"disallowedTools": [
        "Bash", "Write", "Edit", "MultiEdit", "NotebookEdit"]}}}, brain.where()


async def test_a_note_that_arrives_after_the_request_was_superseded_is_dropped():
    # The race the real brain cannot be scheduled into: the brain finished the early
    # request just as the conductor superseded it, so its note arrives afterwards.
    # RacingBrain (a FakeBrainClient) marks the early request superseded while its
    # answer is on the way; what is under test is the conductor's handling of it.
    from brain_client import FakeBrainClient

    class RacingBrain(FakeBrainClient):
        conductor = None

        async def send(self, events, **kw):
            if any(e.get("partial") for e in events):
                self.conductor.early_req[1]["superseded"] = time.time()
            return await super().send(events, **kw)

    brain = RacingBrain([PLATFORM[len("NOTE: "):]], delay=0.05)
    args = parse_args(["--input-wav", "x.wav", "--stt-partials", "0.2", "--brain-early"])
    c = Conductor(args, None, None, brain, Timeline(out=io.StringIO()), ScriptedDetector({}))
    brain.conductor = c
    c.turns[1] = {}
    await c._ask([{"type": "user", "turn": 1, "text": "Which branch is the platform repo on?", "partial": True}],
                 early=True)
    req = c.early_req[1]
    assert req["dropped_note"] == PLATFORM[len("NOTE: "):] and "held_note" not in req
    assert c.scheduler.pending == []
    # The brain hears, with the next request, that its answer was withdrawn.
    assert {"type": "note", "turn": 1, "text": req["dropped_note"], "status": "withdrawn"} in c.brain_events
