# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The voice-mode conductor (conductor.py) defaults to the cascaded talker (VUC-D1.9):
specs/Voice-Channel.md § Real-Time Manager Call Orchestration and § Persistent Voice Call
Contract (the engine's talkers and its default), as the operator decided after window 4b
(2026-11-28): the cascade by default, the speech-to-speech talker selectable and marked
experimental. The call server and the labs page already do this (test_talker_choices.py,
test_engine_endpoint.py).

- With no --talker the conductor builds a CascadedTalker from --stt, --llm and --tts, each
  with a local default or its environment variable, as --stt's auto does.
- A ws:// talker (MiniCPM-o's Realtime server) is still selectable, and the help marks it
  experimental.
- The example configuration uses the default.

No doubles: the talkers are only constructed, never connected, so nothing is reached.
"""

from pathlib import Path

import pytest

from cascade import CascadedTalker
from conductor import build_talker, parse_args
from talkers import RealtimeTalker

HERE = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def no_voice_env(monkeypatch):
    for name in ("VOICE_STT_URL", "VOICE_LLM_URL", "VOICE_TTS_URL"):
        monkeypatch.delenv(name, raising=False)


def test_the_default_talker_is_the_cascade():
    args = parse_args([])
    assert args.talker == "cascade"
    talker = build_talker(args, "Be brief.")
    assert isinstance(talker, CascadedTalker)
    assert (talker.stt_url, talker.llm_url, talker.tts_url) == (
        "http://127.0.0.1:8771", "http://127.0.0.1:8080/v1", "http://127.0.0.1:8772/v1")
    assert (talker.llm_model, talker.voice, talker.instructions) == ("local-default", "af_heart", "Be brief.")


def test_the_cascade_takes_its_services_from_the_options():
    args = parse_args(["--stt", "http://stt.example:8771", "--stt-model", "turbo", "--llm", "http://llm.example/v1",
                       "--llm-model", "qwen", "--tts", "http://tts.example/v1", "--voice", "bf_emma"])
    talker = build_talker(args, "x")
    assert (talker.stt_url, talker.stt_model, talker.llm_url, talker.llm_model, talker.tts_url, talker.voice) == (
        "http://stt.example:8771", "turbo", "http://llm.example/v1", "qwen", "http://tts.example/v1", "bf_emma")


def test_the_cascade_takes_its_services_from_the_environment(monkeypatch):
    monkeypatch.setenv("VOICE_STT_URL", "http://stt.env:8771")
    monkeypatch.setenv("VOICE_LLM_URL", "http://llm.env/v1")
    monkeypatch.setenv("VOICE_TTS_URL", "http://tts.env/v1")
    talker = build_talker(parse_args([]), "x")
    assert (talker.stt_url, talker.llm_url, talker.tts_url) == ("http://stt.env:8771", "http://llm.env/v1", "http://tts.env/v1")


def test_a_local_stt_leaves_the_cascade_on_the_speech_service():
    """--stt local is the conductor's own copy of the user's words; the cascade needs an HTTP service."""
    talker = build_talker(parse_args(["--stt", "local"]), "x")
    assert talker.stt_url == "http://127.0.0.1:8771"


def test_the_speech_to_speech_talker_is_selectable_and_marked_experimental(capsys):
    talker = build_talker(parse_args(["--talker", "ws://127.0.0.1:8770"]), "x")
    assert isinstance(talker, RealtimeTalker)
    with pytest.raises(SystemExit):
        parse_args(["--help"])
    help_text = " ".join(capsys.readouterr().out.split())
    assert "cascade (the default" in help_text
    assert "ws://host:port (a Realtime-subset talker such as MiniCPM-o speech-to-speech; experimental)" in help_text


def test_the_example_configuration_uses_the_default():
    assert parse_args(["--config", str(HERE / "conductor.example.toml")]).talker == "cascade"
