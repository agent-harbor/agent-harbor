# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian STT prompt from the brief's own terms ("BG", adopted 2026-11-28 by
Zahary Karadjov): the hint, the brief writer's terms for the call, then glossary names
up to Whisper's 223 prompt tokens (../bulgarian/realvoice/results/2026-11-28-bg-briefterms.md).

The prompts the comparison measured are registered in
../bulgarian/realvoice/prereg-brief-terms.json, so the strongest check is that the
conductor rebuilds every one of them byte for byte from the same briefs.

No doubles: the token counts use the real Whisper vocabulary (whisper_tokens.py).
The one stand-in is a vocabulary file with the wrong contents, to show that a file
that is not the pinned one is refused. Where no vocabulary is installed (mlx-whisper
is a macOS-arm64 dependency), the tests that count tokens are skipped and say why.
"""

import json
import logging
import sys
from pathlib import Path

import pytest

import whisper_tokens
from call_mode import BULGARIAN, ENGLISH
from talker_prompts_bg import BG_STT_GLOSSARY, BG_STT_GLOSSARY_NAMES, BG_STT_HINT

POC = Path(__file__).resolve().parents[2]
PREREG = json.loads((POC / "bulgarian" / "realvoice" / "prereg-brief-terms.json").read_text(encoding="utf-8"))
GLOSSARY_PROMPT = json.loads((POC / "bulgarian" / "realvoice" / "prereg.json").read_text(encoding="utf-8"))[
    "prompts"]["glossary"]
IDS = ["infra#2492", "gpu-server-002", "x_text_decoding"]
TERMS = ["Voice Channel", "Call Brief", "Urgent Call"]


def _vocabulary_or_skip():
    try:
        return whisper_tokens.counter()
    except whisper_tokens.Unavailable as e:
        pytest.skip(f"no Whisper vocabulary here: {e}")


@pytest.fixture
def count():
    return _vocabulary_or_skip()


# -- the token count -----------------------------------------------------------------


def test_the_count_is_faster_whispers_for_the_registered_prompts(count):
    # The comparison counted with openai/whisper-large-v3's own tokenizer, as faster-whisper
    # encodes a prompt (" " + prompt.strip()); every prompt it filled stopped at 223 or just below.
    assert count(GLOSSARY_PROMPT) == 223
    filled = [p["BG-" + side] for p in PREREG["prompts"].values() for side in ("on", "off")]
    assert all(218 <= count(p) <= whisper_tokens.LIMIT for p in filled)
    assert count("  x ") == count("x")  # stripped, then one leading space, as faster-whisper does


def test_a_vocabulary_file_that_is_not_the_pinned_one_is_refused(tmp_path, monkeypatch):
    bad = tmp_path / "multilingual.tiktoken"
    bad.write_text("IQ== 0\n")
    monkeypatch.setenv(whisper_tokens.VOCAB_ENV, str(bad))
    with pytest.raises(whisper_tokens.Unavailable, match="sha256"):
        whisper_tokens.counter()


def test_a_wrong_vocabulary_is_refused_for_its_hash_even_without_tiktoken(tmp_path, monkeypatch):
    # nixos-ci-bare-002's conductor venv has no tiktoken. The pin check needs none, so the
    # refusal must name the hash there too, not the missing package. A None entry in
    # sys.modules makes `import tiktoken` raise ImportError, as on such a host.
    monkeypatch.setitem(sys.modules, "tiktoken", None)
    bad = tmp_path / "multilingual.tiktoken"
    bad.write_text("IQ== 0\n")
    monkeypatch.setenv(whisper_tokens.VOCAB_ENV, str(bad))
    with pytest.raises(whisper_tokens.Unavailable, match="sha256"):
        whisper_tokens.counter()


def test_a_missing_vocabulary_file_is_unavailable_not_a_crash(tmp_path, monkeypatch):
    monkeypatch.setenv(whisper_tokens.VOCAB_ENV, str(tmp_path / "absent.tiktoken"))
    with pytest.raises(whisper_tokens.Unavailable):
        whisper_tokens.counter()


# -- the prompt ----------------------------------------------------------------------


def test_the_conductor_rebuilds_every_registered_bg_prompt(count):
    """BG on- and off-brief, for all 30 takes: the measured prompts, byte for byte."""
    for take, brief in PREREG["briefs"].items():
        for side in ("on", "off"):
            assert BULGARIAN.stt_prompt([], brief[side]) == PREREG["prompts"][take]["BG-" + side], (take, side)


def test_with_no_brief_terms_the_prompt_stays_the_glossary_prompt():
    # Needs no vocabulary: without terms nothing is counted.
    assert BULGARIAN.stt_prompt([], []) == BULGARIAN.stt_prompt([]) == GLOSSARY_PROMPT
    assert BULGARIAN.stt_prompt(IDS, ()) == BULGARIAN.stt_prompt(IDS)
    assert BULGARIAN.stt_prompt([], ["", "  "]) == GLOSSARY_PROMPT


def test_the_glossary_constant_is_the_names_filled_to_the_limit(count):
    # A name may hold a comma itself ("GUI, TUI and LLM views"), so the prefix is found by joining.
    k = next(k for k in range(len(BG_STT_GLOSSARY_NAMES) + 1)
             if ", ".join(BG_STT_GLOSSARY_NAMES[:k]) == BG_STT_GLOSSARY)
    assert 0 < k < len(BG_STT_GLOSSARY_NAMES)
    assert count(f"{GLOSSARY_PROMPT}, {BG_STT_GLOSSARY_NAMES[k]}") > whisper_tokens.LIMIT


def test_with_identifiers_the_terms_lead_and_the_identifiers_and_hint_end_it(count):
    # The identifiers keep their place (the adopted glossary prompt's): the end, before the
    # hint. faster-whisper keeps the last 223 tokens, and this prompt fits within them.
    p = BULGARIAN.stt_prompt(IDS, TERMS)
    assert p.startswith("Voice Channel, Call Brief, Urgent Call, Session Status, ")
    assert p.endswith(f". {', '.join(IDS)}. {BG_STT_HINT}")
    assert count(p) <= whisper_tokens.LIMIT


def test_terms_are_used_once_and_the_fill_does_not_repeat_them(count):
    p = BULGARIAN.stt_prompt([], ["Call Brief", "call brief", "Start-Up Agent", "Call Brief "])
    body = p[len(BG_STT_HINT) + 1:].split(", ")
    keys = [n.lower().replace(" ", "").replace("-", "") for n in body]
    assert body[:2] == ["Call Brief", "Start-Up Agent"]
    assert len(keys) == len(set(keys))


def test_terms_that_alone_overflow_are_cut_whole_and_the_hint_stays(count):
    many = [f"Project Term Number {i}" for i in range(80)]
    p = BULGARIAN.stt_prompt(IDS, many)
    assert count(p) <= whisper_tokens.LIMIT
    assert p.endswith(f". {', '.join(IDS)}. {BG_STT_HINT}")
    kept = p.split(". ")[0].split(", ")
    assert kept == many[: len(kept)] and 0 < len(kept) < len(many)


def test_english_ignores_the_brief_terms():
    # The approval covers Bulgarian calls only.
    assert ENGLISH.stt_prompt(IDS, TERMS) == ENGLISH.stt_prompt(IDS) == ", ".join(IDS)
    assert ENGLISH.stt_prompt([], TERMS) is None


def test_without_the_vocabulary_the_call_keeps_the_glossary_prompt_and_says_why(monkeypatch, caplog):
    def unavailable():
        raise whisper_tokens.Unavailable("no vocabulary (test)")

    monkeypatch.setattr(whisper_tokens, "counter", unavailable)
    with caplog.at_level(logging.WARNING, logger="call_mode"):
        assert BULGARIAN.stt_prompt([], TERMS) == GLOSSARY_PROMPT
        assert BULGARIAN.stt_prompt(IDS, TERMS) == BULGARIAN.stt_prompt(IDS)
    assert "no vocabulary (test)" in caplog.text and "glossary prompt" in caplog.text


# -- the call ------------------------------------------------------------------------


async def test_a_bulgarian_call_asks_stt_with_the_briefs_terms(count):
    """The conductor passes the brief's identifiers and terms to the call language's prompt.
    The talker is fake_talker.py over a real WebSocket (test_realtime.Server); PromptedSTT
    records the prompt, since recognition is not under test."""
    import asyncio
    import io

    from call_mode import CallConductor, WsOutput
    from conductor import parse_args
    from talkers import RealtimeTalker
    from test_call_mode import SILENCE, SUMMARY, stop
    from test_conductor import ScriptedDetector, until
    from test_realtime import Server
    from timeline import Timeline

    class PromptedSTT:
        def __init__(self):
            self.prompts = []

        async def transcribe(self, pcm, prompt=None):
            self.prompts.append(prompt)
            return "Добре."

    async with Server("subset") as server:
        server.args.speed = 20.0
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        stt = PromptedSTT()
        c = CallConductor(parse_args(["--input-wav", "x.wav"]), talker, stt, None, Timeline(out=io.StringIO()),
                          ScriptedDetector({0: "start", 20: "end"}), kind="urgent", summary=SUMMARY,
                          emit=lambda e: None, stt_ids=IDS, stt_terms=TERMS, language=BULGARIAN)
        out = WsOutput(c.player, lambda pcm: None)
        out.start()
        tasks = [asyncio.create_task(c.talker_loop()), asyncio.create_task(c.ticker())]
        await c.answer()
        for _ in range(30):
            await c.on_frame(SILENCE)
            await asyncio.sleep(0.01)
        await until(lambda: stt.prompts, "STT is asked")
        assert stt.prompts == [BULGARIAN.stt_prompt(IDS, TERMS)]
        assert stt.prompts[0].startswith("Voice Channel, Call Brief, Urgent Call, ")
        await stop(c, talker, out, tasks)
