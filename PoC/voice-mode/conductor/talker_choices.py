# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talkers a staged call may use, as the page offers them.

Two are built in: the English cascade ("cascade": Whisper -> Qwen -> Kokoro),
the default, and MiniCPM-o speech-to-speech ("minicpm"), for experiments only
(the operator after window 4b, 2026-11-28: the cascade "still works best", and
MiniCPM-o "still had noticeable gaps"). More come from a JSON file
(call_server.py --talkers FILE), a list of entries:

    {"id": "cascade-bg-piper", "label": "Cascade (bg, Piper)", "kind": "cascade",
     "options": {"language": "bg", "tts_url": "...", "tts_model": "piper-bg", "tts_voice": "dimitar",
                 "stt_model": "Systran/faster-whisper-large-v3"}}

An entry with a built-in id replaces it. `kind` is "realtime" (a Realtime
talker at the server's --talker URL) or "cascade" (cascade.CascadedTalker,
the server's --stt/--llm/--tts with `options` overriding them). Only the
options the cascade takes are accepted.

`language` ("en", the default, or "bg") is the call's language
(call_mode.LANGUAGES), the conductor contract of VMP's Bulgarian cascades
(2026-11-27): it pins STT to that language, adds its hint to the brief's
identifier prompt, gives the talker that language's instructions and system
items, its warm-up word, and the brief's summary in that language when the
brief has one (call_server.cascade_talker). A Bulgarian cascade must name
its own `tts_url`, since the server's --tts is the English Kokoro service;
without it the entry is refused. The Bulgarian entries are
../call-demo/talkers-bg.json. The server sends `public()` to the page in its
hello, so the page offers whatever it is configured with.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from pathlib import Path

KINDS = ("realtime", "cascade")
CASCADE_OPTIONS = ("stt_url", "stt_model", "llm_url", "llm_model", "tts_url", "tts_model", "tts_voice", "language")
LANGUAGES = ("en", "bg")  # call_mode.LANGUAGES
_ID = re.compile(r"^[a-z0-9][a-z0-9-]{0,39}$")


@dataclass
class TalkerChoice:
    id: str
    label: str
    kind: str
    options: dict = field(default_factory=dict)

    @property
    def language(self) -> str:
        """The call's language: the `language` option, else English."""
        return self.options.get("language", "en")


BUILT_IN = (
    TalkerChoice("cascade", "Cascaded (Whisper → Qwen → Kokoro)", "cascade"),
    TalkerChoice("minicpm", "MiniCPM-o speech-to-speech (experimental)", "realtime"),
)
DEFAULT = "cascade"  # a staged call that names no talker; the page offers it first


def _choice(entry) -> TalkerChoice:
    if not isinstance(entry, dict):
        raise ValueError(f"a talker entry must be an object: {entry!r}")
    tid, label, kind = entry.get("id"), entry.get("label"), entry.get("kind")
    if not isinstance(tid, str) or not _ID.match(tid):
        raise ValueError(f"talker id must be lowercase letters, digits and dashes: {tid!r}")
    if not isinstance(label, str) or not label.strip():
        raise ValueError(f"talker {tid}: a label is required")
    if kind not in KINDS:
        raise ValueError(f"talker {tid}: kind must be one of {', '.join(KINDS)}, not {kind!r}")
    options = entry.get("options") or {}
    allowed = CASCADE_OPTIONS if kind == "cascade" else ()
    unknown = sorted(k for k in options if k not in allowed)
    if unknown:
        raise ValueError(f"talker {tid}: unknown option(s) {', '.join(unknown)} for a {kind} talker")
    if not all(isinstance(v, str) and v for v in options.values()):
        raise ValueError(f"talker {tid}: every option must be a non-empty string")
    language = options.get("language", "en")
    if language not in LANGUAGES:
        raise ValueError(f"talker {tid}: option language must be one of {', '.join(LANGUAGES)}, not {language!r}")
    if language != "en" and "tts_url" not in options:
        raise ValueError(f"talker {tid}: a {language} cascade needs its own tts_url (the server's --tts is English)")
    return TalkerChoice(tid, label.strip(), kind, dict(options))


def load_choices(path) -> list[TalkerChoice]:
    """The built-in talkers, then the file's (an entry with a built-in id replaces it)."""
    choices = list(BUILT_IN)
    if path is None:
        return choices
    entries = json.loads(Path(path).read_text())
    if not isinstance(entries, list):
        raise ValueError("the talkers file must hold a list")
    for entry in entries:
        choice = _choice(entry)
        at = next((i for i, c in enumerate(choices) if c.id == choice.id), None)
        if at is None:
            choices.append(choice)
        else:
            choices[at] = choice
    return choices


def find(choices, tid) -> TalkerChoice | None:
    return next((c for c in choices if c.id == tid), None)


def public(choices) -> list[dict]:
    """What the page is told: each talker's id and label, in order."""
    return [{"id": c.id, "label": c.label} for c in choices]
