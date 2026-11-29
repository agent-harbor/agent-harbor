# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian cascades as call talker choices (cascade-bg-piper,
cascade-bg-bgtts): the choice reaches the parts factory, the call runs in
Bulgarian (call_mode.BULGARIAN), the talker's STT request carries
language=bg, large-v3 and the Bulgarian test's identifier prompt, and the
TTS request names the Bulgarian service's model and voice.

Doubles, and why each is justified:
- test_cascade.Stubs: local aiohttp services in the OpenAI shapes the real
  STT, chat model and TTS speak; the real ones run on the GPU servers, which
  no automated test may use. They record every request, which is what is
  under test here.
- fake_talker.py (test_realtime.Server) stands in for the talker in the call
  server tests, over a real WebSocket, and records the items it was sent
  (the Bulgarian brief and opening).
- PromptSTT, ScriptedDetector: recognition and turn detection are not under
  test; PromptSTT records the prompt the conductor passes.
Nothing is played and no microphone is opened.
"""

import argparse
import asyncio
import io
import json
import re
import sys
from pathlib import Path

import pytest

import call_server
from call_mode import BULGARIAN, ENGLISH
import talker_choices as tc
from call_server import BG_STT_MODEL, Brief, CallServer, Parts, summary_for
from cascade import CascadedTalker
from conductor import parse_args
from talker_prompts import brief_item
from talkers import RealtimeTalker
from talker_prompts_bg import BG_STT_HINT
from test_call_server import next_json
from test_cascade import Stubs, collect
from test_conductor import ScriptedDetector
from test_realtime import Server
from timeline import Timeline

POC = Path(__file__).resolve().parents[2]
TALKERS_BG = POC / "call-demo" / "talkers-bg.json"  # what call-demo/run.sh serve passes as --talkers
sys.path.insert(0, str(POC / "latency" / "tests"))
from testlog import testlog  # noqa: E402,F401 - autouse: every test here writes its own log file
IDS = ["infra#2492", "gpu-server-002", "x_text_decoding"]
TERMS = ["Voice Channel", "Call Brief", "Urgent Call"]  # the brief writer's terms (Brief.terms)


class PromptSTT:
    """Recognition stand-in that records the prompt it was given."""

    def __init__(self, texts):
        self.texts, self.prompts = list(texts), []

    async def transcribe(self, pcm, prompt=None):
        self.prompts.append(prompt)
        await asyncio.sleep(0.01)
        return self.texts.pop(0) if self.texts else ""

    async def close(self):
        pass


def brief(kind, identifiers=(), summary_bg="Резюме на брифа.", terms=()):
    return Brief(kind=kind, title="Fixture title", situation="Fixture situation.",
                 questions=[{"question": "A or B?", "options": ["A", "B"], "recommendation": "B"}],
                 markdown="# Call brief: Fixture title\n", summary="Fixture summary.",
                 why_now="Fixture why now." if kind == "urgent" else None, identifiers=list(identifiers),
                 summary_bg=summary_bg, terms=list(terms))


def needs_whisper_vocabulary():
    """Skip where the Whisper vocabulary is not installed (whisper_tokens.py; mlx-whisper is a
    macOS-arm64 dependency): without it a Bulgarian call keeps the glossary prompt."""
    import whisper_tokens

    try:
        whisper_tokens.counter()
    except whisper_tokens.Unavailable as e:
        pytest.skip(f"no Whisper vocabulary here: {e}")


# -- the language profile -----------------------------------------------------------


def test_the_bulgarian_hint_is_the_bulgarian_tests_own():
    fixture = (POC / "bulgarian" / "fixture.py").read_text()
    hint = re.search(r'^BG_HINT = "(.*)"$', fixture, re.M).group(1)
    assert BG_STT_HINT == hint
    assert ENGLISH.stt_prompt(IDS) == ", ".join(IDS) and ENGLISH.stt_prompt([]) is None


def test_the_bulgarian_stt_prompt_is_the_adopted_glossary_prompt():
    """The real-voice comparison's winner, adopted 2026-11-28 by Zahary Karadjov
    (../bulgarian/realvoice/results/2026-11-28-bg-realvoice.md): with no brief identifiers the
    prompt is the registered glossary prompt, byte for byte."""
    prereg = json.loads((POC / "bulgarian" / "realvoice" / "prereg.json").read_text(encoding="utf-8"))
    assert BULGARIAN.stt_prompt([]) == prereg["prompts"]["glossary"]
    assert BULGARIAN.stt_prompt([]).startswith(BG_STT_HINT + " ")


def test_with_brief_identifiers_the_glossary_names_come_first_so_whisper_drops_them_first():
    # faster-whisper keeps a prompt's last 223 tokens; the identifiers and the hint end the
    # prompt, so a long prompt loses glossary names, never the brief's identifiers or the hint.
    p = BULGARIAN.stt_prompt(IDS)
    assert p.endswith(f"{', '.join(IDS)}. {BG_STT_HINT}")
    assert p.startswith("Session Status, ") and BG_STT_HINT not in p[: -len(BG_STT_HINT)]


@pytest.mark.parametrize("text, ends", [
    ("Добре, довиждане.", True), ("Чао!", True), ("Това е всичко, благодаря.", True),
    ("Край на разговора.", True), ("Затварям.", True), ("Okay, goodbye.", True),
    ("Да кажем довиждане на стария клон?", False), ("Затварям ли задачата сега или после?", False),
    ("Кой ще затвори задачата?", False), ("Изберете вариант А.", False),
])
def test_bulgarian_end_phrases(text, ends):
    assert BULGARIAN.end(text) is ends
    if not re.search("[A-Za-z]", text):
        assert ENGLISH.end(text) is False  # an English call does not end on Bulgarian words


@pytest.mark.parametrize("text, moves", [
    ("Следващата точка.", True), ("Добре, нататък.", True), ("Пропусни това.", True),
    ("Да минем на следващата.", True), ("Next.", True),
    ("Какво е следващото?", False), ("Следващата стъпка е тестът.", False),
])
def test_bulgarian_next_phrases(text, moves):
    assert BULGARIAN.next(text) is moves


def test_bulgarian_promises_and_texts():
    assert BULGARIAN.promised("Мисля, че е опашката, но нека проверя.")
    assert BULGARIAN.promised("Let me check.") and not BULGARIAN.promised("Вариант А е препоръката.")
    for text in (*BULGARIAN.openings.values(), BULGARIAN.note_template, BULGARIAN.follow_up,
                 BULGARIAN.next_item(2, 3), BULGARIAN.so_far([{"title": "T", "decisions": ["A"]}], 2, 3),
                 BULGARIAN.instructions("Harbor")):
        assert re.search("[а-яА-Я]{4}", text), text[:60]
    # The machine markers stay as the English ones are, for the talker and the tests that match them.
    assert BULGARIAN.openings["urgent"].startswith("[call opens]")
    assert BULGARIAN.note_template.startswith("[from the agent] {note}")
    assert BULGARIAN.next_item(2, 3).startswith("[next item]") and "2 от 3" in BULGARIAN.next_item(2, 3)
    instructions = BULGARIAN.instructions("Harbor")
    assert "Ти си Harbor" in instructions and '"[call brief]"' in instructions and '"[from the agent]"' in instructions
    assert "Нека проверя." in instructions and "{" not in instructions  # every placeholder filled
    with pytest.raises(ValueError):
        BULGARIAN.opening("other")


# -- the talker choices -----------------------------------------------------------


def bg_choices():
    return tc.load_choices(TALKERS_BG)


def test_the_bulgarian_talkers_file():
    choices = bg_choices()
    assert [c.id for c in choices] == ["cascade", "minicpm", "cascade-bg-piper", "cascade-bg-bgtts"]
    assert tc.public(choices)[2:] == [{"id": "cascade-bg-piper", "label": "Cascade (bg, Piper)"},
                                      {"id": "cascade-bg-bgtts", "label": "Cascade (bg, BgTTS)"}]
    bg = [tc.find(choices, t) for t in ("cascade-bg-piper", "cascade-bg-bgtts")]
    assert [(c.kind, c.language, c.options["tts_model"], c.options["tts_voice"]) for c in bg] == \
        [("cascade", "bg", "piper-bg", "dimitar"), ("cascade", "bg", "bgtts", "dimitar")]
    assert {c.options["tts_url"] for c in bg} == {"http://gpu-server-002.home.arpa:8773/v1"}
    assert tc.find(choices, "cascade").language == "en"
    b = brief("urgent")
    assert summary_for(b, "bg") == "Резюме на брифа." and summary_for(b, "en") == "Fixture summary."
    assert summary_for(brief("urgent", summary_bg=None), "bg") == "Fixture summary."


@pytest.mark.parametrize("options, problem", [
    ({"language": "fr", "tts_url": "http://x/v1"}, "option language must be one of en, bg"),
    ({"language": "bg"}, "needs its own tts_url"),  # the server's --tts is the English Kokoro
])
def test_a_bad_language_entry_is_refused(tmp_path, options, problem):
    path = tmp_path / "talkers.json"
    path.write_text(json.dumps([{"id": "x", "label": "x", "kind": "cascade", "options": options}]))
    with pytest.raises(ValueError, match=problem):
        tc.load_choices(path)


def opts(**kw):
    base = dict(stt="http://stt:8771", stt_model="turbo", llm="http://llm:8080/v1", llm_model="local-default",
                name="Harbor", tts="http://tts:8772/v1", tts_voice="af_heart")
    return argparse.Namespace(**{**base, **kw})


@pytest.mark.parametrize("choice, model", [("cascade-bg-piper", "piper-bg"), ("cascade-bg-bgtts", "bgtts")])
def test_the_factory_builds_each_bulgarian_cascade(choice, model):
    t = call_server.cascade_talker(opts(), tc.find(bg_choices(), choice), brief("urgent", IDS))
    assert isinstance(t, CascadedTalker)
    assert (t.tts_url, t.tts_model, t.voice) == ("http://gpu-server-002.home.arpa:8773/v1", model, "dimitar")
    assert (t.stt_url, t.stt_model, t.stt_language) == ("http://stt:8771", "Systran/faster-whisper-large-v3", "bg")
    assert t.stt_prompt == BULGARIAN.stt_prompt(IDS) and t.instructions == BULGARIAN.instructions("Harbor")
    assert t.warm_text == "Здравей." and t.llm_url == "http://llm:8080/v1"
    # A Bulgarian entry with no stt_model gets the Bulgarian test's best model, not the server's turbo.
    bare = tc.TalkerChoice("x", "x", "cascade", {"language": "bg", "tts_url": "http://bg/v1"})
    assert call_server.cascade_talker(opts(), bare, brief("urgent")).stt_model == BG_STT_MODEL


def test_a_bulgarian_cascade_leads_its_stt_prompt_with_the_briefs_terms():
    # "BG", adopted 2026-11-28 by Zahary Karadjov: the brief's terms, then glossary names.
    needs_whisper_vocabulary()
    t = call_server.cascade_talker(opts(), tc.find(bg_choices(), "cascade-bg-piper"), brief("urgent", IDS, terms=TERMS))
    assert t.stt_prompt == BULGARIAN.stt_prompt(IDS, TERMS) != BULGARIAN.stt_prompt(IDS)
    assert t.stt_prompt.startswith("Voice Channel, Call Brief, Urgent Call, ")
    english = call_server.cascade_talker(opts(), tc.find(bg_choices(), "cascade"), brief("urgent", IDS, terms=TERMS))
    assert english.stt_prompt is None


def test_the_english_cascade_choice_is_unchanged():
    t = call_server.cascade_talker(opts(), tc.find(bg_choices(), "cascade"), brief("urgent", IDS))
    assert (t.stt_language, t.stt_prompt, t.warm_text, t.tts_model, t.voice) == ("en", None, "Hello.", "kokoro",
                                                                                   "af_heart")
    assert t.instructions == ENGLISH.instructions("Harbor")


async def test_the_talkers_stt_and_tts_requests_carry_the_bulgarian_settings():
    async with Stubs(heard="Има ли провален тест?", reply="Не, нищо не се е провалило. Чака на опашката.") as s:
        await s.talker.close()
        base = s.talker.stt_url
        t = CascadedTalker(stt_url=base, llm_url=f"{base}/v1", tts_url=f"{base}/v1",
                           instructions=BULGARIAN.instructions("Harbor"), stt_model="Systran/faster-whisper-large-v3",
                           tts_model="bgtts", voice="dimitar", stt_language="bg", stt_prompt=BULGARIAN.stt_prompt(IDS))
        s.talker = t
        await t.connect()
        await t.begin_user_audio()
        await t.append(b"\0\0" * 16000)
        await t.commit_and_respond()
        seen = await collect(t)
        sent = s.stt_bodies[0]
        assert sent["language"] == "bg" and sent["model"] == "Systran/faster-whisper-large-v3"
        assert sent["prompt"] == BULGARIAN.stt_prompt(IDS)  # the adopted glossary prompt, ids and hint last
        assert sent["prompt"].endswith(f"{', '.join(IDS)}. {BG_STT_HINT}")
        assert s.chat_bodies[0]["messages"][0]["content"] == BULGARIAN.instructions("Harbor")
        assert s.chat_bodies[0]["messages"][-1] == {"role": "user", "content": "Има ли провален тест?"}
        assert s.tts_texts == ["Не, нищо не се е провалило.", "Чака на опашката."]
        assert seen[-1].status == "completed" and any(e.kind == "audio" for e in seen)


async def test_the_english_cascade_is_unchanged():
    async with Stubs() as s:  # the default talker: no language other than en, no prompt
        await s.talker.begin_user_audio()
        await s.talker.append(b"\0\0" * 1600)
        await s.talker.commit_and_respond()
        await collect(s.talker)
        assert s.stt_bodies[0]["language"] == "en" and "prompt" not in s.stt_bodies[0]


# -- a Bulgarian call end to end, on the fake talker ----------------------------------


class Harness:
    """test_call_server.Harness with the factory recording its brief, and PromptSTT."""

    def __init__(self, talker_server, stt_texts=(), script=None, terms=(), **server_kw):
        self.talker_server, self.stt_texts, self.script = talker_server, list(stt_texts), script or {}
        self.asked, self.stts = [], []
        self.call_server = CallServer(self.parts, lambda kind: brief(kind, IDS, terms=terms), log=lambda *_: None,
                                      **server_kw)

    async def parts(self, kind, b, choice):
        self.asked.append((choice, b.title))
        talker = RealtimeTalker(self.talker_server.url, instructions="x")
        await talker.connect()
        stt = PromptSTT(self.stt_texts)
        self.stts.append(stt)
        return Parts(args=parse_args(["--note-grace", "0.3"]), talker=talker, stt=stt, brain=None,
                     detector=ScriptedDetector(self.script), timeline=Timeline(out=io.StringIO()))

    async def __aenter__(self):
        from aiohttp import ClientSession
        from aiohttp.test_utils import TestServer

        self.server = TestServer(self.call_server.app())
        await self.server.start_server()
        self.http = ClientSession()
        return self

    async def __aexit__(self, *exc):
        await self.http.close()
        await self.server.close()

    async def page(self):
        ws = await self.http.ws_connect(self.server.make_url("/call-demo/ws"))
        return ws, await ws.receive_json(timeout=5)


async def test_a_bulgarian_call_runs_in_bulgarian():
    async with Server("subset", canned="Здравей.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=["Добре, довиждане."], script={5: "start", 30: "end"},
                           talkers=bg_choices()) as h:
            page, hello = await h.page()
            assert hello["talkers"] == tc.public(bg_choices())
            await page.send_json({"type": "stage", "kind": "urgent", "delay_s": 0, "talker": "cascade-bg-piper"})
            ring = await next_json(page, "ring")
            assert ring["talker"] == "cascade-bg-piper"
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            await next_json(page, "transcript")  # the opening
            for _ in range(60):
                await page.send_bytes(bytes(640))
                await asyncio.sleep(0.01)
            ended = await next_json(page, "ended", timeout=20)
            assert ended["reason"] == "user_requested"  # the Bulgarian end phrase ended it
            items = talker.sessions[0].items
            assert items[0] == ("text", "system", brief_item("Резюме на брифа."))  # the Bulgarian summary
            assert items[1] == ("text", "system", BULGARIAN.openings["urgent"])
            assert h.asked == [("cascade-bg-piper", "Fixture title")]
            assert h.stts[0].prompts == [BULGARIAN.stt_prompt(IDS)]  # the assistant's copy: ids + hint
            await page.close()


async def test_a_bulgarian_calls_stt_prompt_leads_with_the_briefs_terms():
    needs_whisper_vocabulary()
    async with Server("subset", canned="Здравей.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=["Добре, довиждане."], script={5: "start", 30: "end"},
                           talkers=bg_choices(), terms=TERMS) as h:
            page, _hello = await h.page()
            await page.send_json({"type": "stage", "kind": "urgent", "delay_s": 0, "talker": "cascade-bg-piper"})
            ring = await next_json(page, "ring")
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            await next_json(page, "transcript")  # the opening
            for _ in range(60):
                await page.send_bytes(bytes(640))
                await asyncio.sleep(0.01)
            await next_json(page, "ended", timeout=20)
            assert h.stts[0].prompts == [BULGARIAN.stt_prompt(IDS, TERMS)]  # the assistant's copy
            assert h.stts[0].prompts[0].startswith("Voice Channel, Call Brief, Urgent Call, ")
            await page.close()


async def test_bulgarian_choices_are_offered_only_with_the_talkers_file():
    async with Server("subset") as talker, Harness(talker) as h:  # no --talkers: the built-in two
        page, hello = await h.page()
        assert [t["id"] for t in hello["talkers"]] == ["cascade", "minicpm"]
        problem = await h.call_server.stage("urgent", 0, "cascade-bg-bgtts")
        assert problem == "talker must be one of cascade, minicpm" and h.asked == []
        await page.close()
