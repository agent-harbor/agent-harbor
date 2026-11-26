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
- LateReturnAgent is brain.py's real AcpAgent (driving fake_acp_agent.py)
  whose open_turn returns only once the agent's first tool call is in the
  turn's trace. That is what a loaded host can do between sending the
  prompt and the caller's next line; nothing else makes that interleaving
  certain, and it is the one that lost a request's "working" event.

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
sys.path.insert(0, str(BRAIN.parent))

import brain as brain_py  # noqa: E402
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

    def __init__(self, tmp, rules, extra_args=()):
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
             "--cwd", str(tmp / "workspace"), "--agent-command", f"{sys.executable} {FAKE_AGENT}",
             *extra_args],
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


CONVERSATION_START = "A new voice conversation has started"


def assert_a_running_target_carries_nothing(brain, early, amend, where):
    """The early request was running when it was amended, so its prompt (and
    the context in it: here the conversation start) had already reached the
    agent; the amend must not send that context again."""
    trace = {r["id"]: r for r in brain.trace()}
    assert trace[early["id"]]["carried_events"] == 0 and trace[amend["id"]]["carried_events"] == 0, (trace, where)
    prompts = brain.thinker_prompts()
    assert CONVERSATION_START in prompts[0], (prompts, where)
    assert "\n".join(prompts).count(CONVERSATION_START) == 1, (prompts, where)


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
    assert_a_running_target_carries_nothing(brain, early, amend, where)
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
    assert_a_running_target_carries_nothing(brain, early, amend, where)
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


async def test_an_amend_of_a_queued_request_delivers_its_context_once(brain_process):
    # r1 waits behind r0, whose answer is held by its gate, and carries context
    # (a screen reading and what the talker said) with its partial. The amend r2
    # supersedes r1 before it runs: r1 never reaches the agent, so its context
    # must go with r2, once, and r1 must end with no note.
    brain = brain_process([{"match": "infra", "reply": INFRA},
                           {"match": "platform", "reply": PLATFORM, "gate": "platform"}])
    client = BrainClient(brain.url, "Harbor")
    marker = "carried_marker_ident"
    screen = {"type": "screen", "trigger": "speech_start", "app": "Visual Studio Code", "window": "infra.nix",
              "identifiers": [marker], "text": f"let {marker} = 1;", "sources": ["window", "ocr"]}
    talker = {"type": "talker", "text": "Give me a second to look."}
    partial = "Which branch is the infra repo"
    streams = {"r0": [], "r1": [], "r2": []}

    def recorder(rid):
        return lambda e, t: streams[rid].append(e)

    try:
        r0 = asyncio.create_task(client.send([{"type": "user", "text": "Which branch is the platform repo on?"}],
                                             on_event=recorder("r0"), request_id="r0"))
        await until(lambda: any(e["event"] == "working" for e in streams["r0"]), "r0 is running")
        r1 = asyncio.create_task(client.send([screen, talker, {"type": "user", "text": partial, "partial": True}],
                                             on_event=recorder("r1"), request_id="r1"))
        await until(lambda: any(e["event"] == "accepted" for e in streams["r1"]), "r1 was accepted")
        assert {r["id"]: r["state"] for r in brain.trace()}["r1"] == "queued", brain.where()
        r2 = asyncio.create_task(client.send(
            [{"type": "user", "text": "Which branch is the infra repo on?", "corrects": partial, "change": "extends"}],
            on_event=recorder("r2"), request_id="r2", amends="r1", change="extends"))
        await until(lambda: any(e["event"] == "accepted" for e in streams["r2"]), "r2 was accepted")
        brain.release("platform")
        done0, done1, done2 = await asyncio.wait_for(asyncio.gather(r0, r1, r2), 30)
    finally:
        await client.close()
    where = brain.where()
    accepted = next(e for e in streams["r2"] if e["event"] == "accepted")
    assert accepted["amends"] == {"id": "r1", "state": "queued"}, (accepted, where)
    # The stale request: superseded before it ran, no note, nothing sent to the agent for it.
    assert done1["status"] == "superseded" and done1["note"] is None, (done1, where)
    assert done1["superseded_by"] == "r2" and not any(e["event"] == "note" for e in streams["r1"]), where
    assert done0["status"] == "completed" and done2["status"] == "completed", (done0, done2, where)
    assert "live branch" in done2["note"], (done2, where)
    # The agent got two prompts (r0, r2): r1's context once, in r2's prompt; never its partial.
    prompts = brain.thinker_prompts()
    assert len(prompts) == 2, (prompts, where)
    everything = "\n".join(prompts)
    assert everything.count(marker) == 2 and prompts[1].count(marker) == 2, (prompts, where)  # identifiers + text
    assert everything.count('Talker: "Give me a second to look."') == 1 and talker["text"] in prompts[1], where
    assert "partial transcript" not in everything and "Your work on the partial" not in prompts[1], where
    assert prompts[1].index(marker) < prompts[1].index("Which branch is the infra repo on?"), (prompts[1], where)
    assert {r["id"]: r["carried_events"] for r in brain.trace()} == {"r0": 0, "r1": 0, "r2": 2}, where


def screen_event(marker, window):
    return {"type": "screen", "trigger": "speech_start", "app": "Visual Studio Code", "window": window,
            "identifiers": [marker], "text": f"let {marker} = 1;", "sources": ["window", "ocr"]}


async def test_a_second_amend_of_a_queued_amend_delivers_both_contexts_once(brain_process):
    # r1 (a partial, with a screen reading and what the talker said) waits behind
    # r0, whose answer is held by its gate. r2 amends r1 while r1 is queued, so it
    # takes over r1's context and adds a screen reading of its own; r3 amends r2
    # while r2 is still queued. Neither r1 nor r2 ever runs: r3 must deliver all
    # three events, once each, and none of the user words r2 and r3 replace.
    brain = brain_process([{"match": "infra", "reply": INFRA},
                           {"match": "platform", "reply": PLATFORM, "gate": "platform"}])
    client = BrainClient(brain.url, "Harbor")
    first, second = "first_screen_ident", "second_screen_ident"
    talker = {"type": "talker", "text": "Give me a second to look."}
    partial = "What is the docs repo"
    middle = "What branch is the docs repo on?"
    final = "Which branch is the infra repo on?"
    streams = {rid: [] for rid in ("r0", "r1", "r2", "r3")}

    def send(rid, events, **kw):
        return asyncio.create_task(client.send(events, on_event=lambda e, t: streams[rid].append(e),
                                               request_id=rid, **kw))

    def accepted(rid):
        return any(e["event"] == "accepted" for e in streams[rid])

    try:
        r0 = send("r0", [{"type": "user", "text": "Which branch is the platform repo on?"}])
        await until(lambda: any(e["event"] == "working" for e in streams["r0"]), "r0 is running")
        r1 = send("r1", [screen_event(first, "docs.md"), talker, {"type": "user", "text": partial, "partial": True}])
        await until(lambda: accepted("r1"), "r1 was accepted")
        r2 = send("r2", [screen_event(second, "infra.nix"),
                         {"type": "user", "text": middle, "corrects": partial, "change": "differs"}],
                  amends="r1", change="differs")
        await until(lambda: accepted("r2"), "r2 was accepted")
        assert {r["id"]: r["state"] for r in brain.trace()}["r2"] == "queued", brain.where()
        r3 = send("r3", [{"type": "user", "text": final, "corrects": middle, "change": "differs"}],
                  amends="r2", change="differs")
        await until(lambda: accepted("r3"), "r3 was accepted")
        brain.release("platform")
        done = dict(zip(streams, await asyncio.wait_for(asyncio.gather(r0, r1, r2, r3), 30)))
    finally:
        await client.close()
    where = brain.where()
    assert next(e for e in streams["r3"] if e["event"] == "accepted")["amends"] == {"id": "r2", "state": "queued"}
    for rid, successor in (("r1", "r2"), ("r2", "r3")):
        assert done[rid]["status"] == "superseded" and done[rid]["note"] is None, (done[rid], where)
        assert done[rid]["superseded_by"] == successor, (done[rid], where)
        assert not any(e["event"] == "note" for e in streams[rid]), (streams[rid], where)
    assert done["r3"]["status"] == "completed" and "live branch" in done["r3"]["note"], (done["r3"], where)
    prompts = brain.thinker_prompts()
    assert len(prompts) == 2 and final in prompts[1], (prompts, where)  # r0 and r3
    everything = "\n".join(prompts)
    for marker in (first, second):
        assert everything.count(marker) == 2 and prompts[1].count(marker) == 2, (marker, prompts, where)
    assert everything.count(f'Talker: "{talker["text"]}"') == 1 and talker["text"] in prompts[1], (prompts, where)
    # No partial words: r1's partial is gone, r2's words appear only as what r3 corrects.
    assert partial not in everything and "partial transcript" not in everything, (prompts, where)
    assert everything.count(middle) == 1 and f'the partial "{middle}" was wrong' in prompts[1], (prompts, where)
    assert "Your work on the partial" not in everything, (prompts, where)
    assert prompts[1].index(first) < prompts[1].index(second) < prompts[1].index(final), (prompts[1], where)
    carried = {r["id"]: r["carried_events"] for r in brain.trace()}
    assert carried == {"r0": 0, "r1": 0, "r2": 2, "r3": 3}, (carried, where)


REUSE = "reuse what you already found if it still applies.)"
DROP = "drop it and answer the final words.)"


@pytest.mark.parametrize("second, third, middle, final, combined", [
    # r2 goes on from r1's partial, r3 changes r2's words: the work on the partial may not apply.
    ("extends", "differs", "Which branch is the platform repo on?", "Which branch is the infra repo on?", "differs"),
    # Both go on from the words before: what the agent found for the partial still applies.
    ("extends", "extends", "Which branch is the platform repo on?",
     "Which branch is the platform repo on right now?", "extends"),
    # r2 already changed the partial's words; r3 going on from r2 does not make the work apply again.
    ("differs", "extends", "Which branch is the infra repo", "Which branch is the infra repo on?", "differs"),
], ids=["extends-then-differs", "extends-then-extends", "differs-then-extends"])
async def test_an_amend_of_a_queued_amend_tells_the_agent_its_turn_was_stopped(brain_process, second, third, middle,
                                                                               final, combined):
    # r1's partial is running; r2 amends it (`second`), which stops r1's turn,
    # but the scripted agent holds the cancelled turn's result (its cancel_gate),
    # so r2 is still queued when r3 amends it (`third`). r2 never runs, so its
    # prompt, which would have said that the work on r1's partial was stopped,
    # is never sent: r3's must say so, once, and tell the agent to reuse that
    # work only if both amends went on from the words before (inherit_stop).
    partial = "Which branch is the platform repo"
    brain = brain_process([{"match": "right now", "reply": RIGHT_NOW}, {"match": "infra", "reply": INFRA},
                           {"match": "platform", "reply": PLATFORM, "gate": "platform",
                            "cancel_gate": "platform-cancel"}])
    client = BrainClient(brain.url, "Harbor")
    streams = {rid: [] for rid in ("r1", "r2", "r3")}

    def send(rid, events, **kw):
        return asyncio.create_task(client.send(events, on_event=lambda e, t: streams[rid].append(e),
                                               request_id=rid, **kw))

    try:
        r1 = send("r1", [{"type": "user", "text": partial, "partial": True}])
        await until(lambda: any(e["event"] == "working" for e in streams["r1"]), "r1 is running")
        r2 = send("r2", [{"type": "user", "text": middle, "corrects": partial, "change": second}],
                  amends="r1", change=second)
        await until(lambda: any(e["event"] == "accepted" for e in streams["r2"]), "r2 was accepted")
        await until(lambda: brain.agent_events("cancel"), "r1's turn was cancelled")
        assert {r["id"]: r["state"] for r in brain.trace()}["r2"] == "queued", brain.where()
        r3 = send("r3", [{"type": "user", "text": final, "corrects": middle, "change": third}],
                  amends="r2", change=third)
        await until(lambda: any(e["event"] == "accepted" for e in streams["r3"]), "r3 was accepted")
        brain.release("platform-cancel")
        done = dict(zip(streams, await asyncio.wait_for(asyncio.gather(r1, r2, r3), 30)))
    finally:
        await client.close()
    where = brain.where()
    assert [e["amends"] for e in (streams["r2"][0], streams["r3"][0])] == [
        {"id": "r1", "state": "running"}, {"id": "r2", "state": "queued"}], (streams, where)
    assert done["r1"]["status"] == "superseded" and done["r2"]["status"] == "superseded", (done, where)
    assert done["r1"]["note"] is None and done["r2"]["note"] is None, (done, where)
    expected_note = RIGHT_NOW if "right now" in final else INFRA
    assert done["r3"]["status"] == "completed" and done["r3"]["note"] == expected_note[len("NOTE: "):], (done, where)
    assert [r["stop_reason"] for r in brain.agent_events("result")[1:]] == ["cancelled", "end_turn"], where
    prompts = brain.thinker_prompts()
    assert len(prompts) == 2 and "partial transcript" in prompts[0] and final in prompts[1], (prompts, where)
    everything = "\n".join(prompts)
    assert everything.count("Your work on the partial") == 1, (prompts, where)
    wanted, unwanted = (REUSE, DROP) if combined == "extends" else (DROP, REUSE)
    assert f'(Your work on the partial "{partial}" was stopped' in prompts[1] and wanted in prompts[1], (
        prompts[1], where)
    assert unwanted not in everything, (prompts, where)
    trace = {r["id"]: r for r in brain.trace()}
    assert trace["r2"]["stopped"] == {"partial": partial, "change": second}, (trace["r2"], where)
    assert trace["r3"]["stopped"] == {"partial": partial, "change": combined}, (trace["r3"], where)
    assert [trace[rid]["carried_events"] for rid in ("r1", "r2", "r3")] == [0, 0, 0], where


class LateReturnAgent(brain_py.AcpAgent):
    """open_turn returns only after the agent's tool call was recorded (or,
    for a turn without one such as the warm-up, after it ended): the reader
    thread got there before the caller of open_turn ran again."""

    def open_turn(self, text, *args, **kwargs):
        turn = super().open_turn(text, *args, **kwargs)
        deadline = time.time() + 30
        while not (any(e["what"] == "tool_call" for e in turn.trace) or turn.ended.is_set()):
            if time.time() > deadline:
                raise AssertionError(f"the scripted agent neither called a tool nor ended its turn: {turn.trace}")
            time.sleep(0.01)
        return turn


def test_a_tool_call_reported_before_open_turn_returns_still_reaches_the_client(tmp_path):
    # The agent's first session/update can be recorded, on AcpAgent's reader
    # thread, before open_turn returns to Brain._run. The request's progress
    # listener must already be on the turn by then, or the "working" event
    # for that tool call is lost and a client waiting for it (the amend tests
    # above: "r1 is running") hangs.
    script = tmp_path / "script.json"
    script.write_text(json.dumps({"rules": [{"match": "platform", "reply": PLATFORM}], "default": "NOTHING"}))
    agent_log = tmp_path / "agent.jsonl"
    env = dict(os.environ, FAKE_ACP_SCRIPT=str(script), FAKE_ACP_GATES=str(tmp_path), FAKE_ACP_LOG=str(agent_log))
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    agent = LateReturnAgent([sys.executable, str(FAKE_AGENT)], str(workspace), False, env)
    try:
        agent.start(str(workspace))
        b = brain_py.Brain(agent, None, "Harbor", str(workspace))
        req = b.submit({"id": "r1", "events": [{"type": "user", "text": "Which branch is the platform repo on?"}]})
        events = []
        while not events or events[-1]["event"] != "done":
            events.append(req.out.get(timeout=30))
    finally:
        agent.proc.terminate()
        agent.proc.wait(timeout=10)
    where = f"(agent log {agent_log})"
    assert [(e["event"], e.get("status")) for e in events] == [
        ("accepted", None), ("working", "started"), ("working", "completed"), ("note", None),
        ("done", "completed")], (events, where)
