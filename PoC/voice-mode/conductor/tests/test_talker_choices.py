# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talkers a staged call may use (talker_choices.py): the two built in,
and more from a file. VMP adds Bulgarian cascades (2026-11-27,
vuc-bg-cascades-page-request); the page offers whatever the server is
configured with. No doubles: the module reads a file and returns data."""

import json

import pytest

import talker_choices as tc


def test_the_built_in_talkers_are_the_defaults():
    """The cascade first, as the default; MiniCPM-o for experiments only (the
    operator after window 4b, 2026-11-28: "The Qwen pipeline still works best")."""
    choices = tc.load_choices(None)
    assert [(c.id, c.kind) for c in choices] == [("cascade", "cascade"), ("minicpm", "realtime")]
    assert tc.DEFAULT == "cascade" == choices[0].id
    assert choices[0].label == "Cascaded (Whisper → Qwen → Kokoro)"
    assert choices[1].label == "MiniCPM-o speech-to-speech (experimental)"


def test_more_talkers_come_from_a_file(tmp_path):
    path = tmp_path / "talkers.json"
    path.write_text(json.dumps([
        {"id": "cascade-bg-piper", "label": "Cascade (bg, Piper)", "kind": "cascade",
         "options": {"tts_url": "http://gpu-server-002.home.arpa:8773/v1", "tts_voice": "dimitar",
                     "stt_model": "large-v3"}},
        {"id": "cascade", "label": "Cascade (en, Kokoro)", "kind": "cascade"},
    ]))
    choices = tc.load_choices(path)
    assert [c.id for c in choices] == ["cascade", "minicpm", "cascade-bg-piper"]
    assert tc.find(choices, "cascade").label == "Cascade (en, Kokoro)"  # a file entry replaces a built-in one
    bg = tc.find(choices, "cascade-bg-piper")
    assert bg.options == {"tts_url": "http://gpu-server-002.home.arpa:8773/v1", "tts_voice": "dimitar",
                          "stt_model": "large-v3"}
    assert tc.find(choices, "nope") is None
    assert tc.public(choices)[2] == {"id": "cascade-bg-piper", "label": "Cascade (bg, Piper)"}


@pytest.mark.parametrize("entry,problem", [
    ({"id": "Bad Id", "label": "x", "kind": "cascade"}, "id"),
    ({"id": "x", "label": "", "kind": "cascade"}, "label"),
    ({"id": "x", "label": "x", "kind": "gemini"}, "kind"),
    ({"id": "x", "label": "x", "kind": "cascade", "options": {"stt_language": "bg"}}, "option"),
    ({"id": "x", "label": "x", "kind": "cascade", "options": {"language": "fr"}}, "language"),
    ({"id": "x", "label": "x", "kind": "realtime", "options": {"tts_voice": "a"}}, "option"),
])
def test_a_bad_entry_is_refused_with_what_is_wrong(tmp_path, entry, problem):
    path = tmp_path / "talkers.json"
    path.write_text(json.dumps([entry]))
    with pytest.raises(ValueError, match=problem):
        tc.load_choices(path)


def test_a_cascade_choice_overrides_the_servers_defaults():
    import argparse

    from call_server import cascade_settings

    opts = argparse.Namespace(stt="http://stt", stt_model="turbo", llm="http://llm/v1", llm_model="local-default",
                              tts="http://tts/v1", tts_voice="af_heart")
    plain = tc.find(tc.load_choices(None), "cascade")
    assert cascade_settings(opts, plain) == {"stt_url": "http://stt", "stt_model": "turbo", "llm_url": "http://llm/v1",
                                             "llm_model": "local-default", "tts_url": "http://tts/v1",
                                             "tts_model": "kokoro", "voice": "af_heart"}
    bg = tc.TalkerChoice("cascade-bg-piper", "Cascade (bg, Piper)", "cascade",
                         {"tts_url": "http://bgtts/v1", "tts_model": "piper", "tts_voice": "dimitar",
                          "stt_model": "large-v3"})
    s = cascade_settings(opts, bg)
    assert (s["tts_url"], s["tts_model"], s["voice"], s["stt_model"], s["llm_url"]) == \
        ("http://bgtts/v1", "piper", "dimitar", "large-v3", "http://llm/v1")
