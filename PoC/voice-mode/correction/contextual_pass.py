# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Strategy 4, the contextual correction pass (Voice-Transcription.md § Stage
2, "4. Contextual Correction Pass", `contextual_pass`; milestone VUC-T5;
preregistration.md "T5").

A language model is given the transcript, the candidate identifiers and the
surface's context, and returns the corrected transcript with its Correction
records (`source: 'context'`). Measured alone: its candidates are the
context vocabulary (V_ctx), not strategies 1-3's output.

The model is the one C1 used (../brief/llm.py): gpu-server-001's llama.cpp
server, the responder preset, temperature 0, top_p 1, a fixed seed, thinking
off, a strict JSON schema. No key, no Keychain, no `ah ask`.

`parse_reply()` is pure (the checker re-runs it on the stored replies):
spans are found in the transcript and in the model's text, a correction
whose original text is not in the transcript is invalid, and an unusable
reply leaves the transcript unchanged. `additions()` is the pre-registered
"no content not spoken" check.
"""

from __future__ import annotations

import json
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

from common import PUNCT, Correction, CorrectionResult, context_terms, tokens_words

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "brief"))

import llm  # noqa: E402  (../brief/llm.py: C1's client and fixed settings)

NAME = "t5"
STRATEGY = "the contextual pass (strategy 4)"
PROMPT = HERE / "prompts" / "contextual_pass.txt"
MAX_TOKENS = 512
SCHEMA = {
    "type": "object",
    "properties": {
        "corrected": {"type": "string"},
        "corrections": {"type": "array", "items": {
            "type": "object",
            "properties": {"original_text": {"type": "string"}, "corrected_text": {"type": "string"}},
            "required": ["original_text", "corrected_text"], "additionalProperties": False}},
    },
    "required": ["corrected", "corrections"],
    "additionalProperties": False,
}


def exact_tokens(s: str) -> list[str]:
    """T1's exact tokens (stt_prompt_bench.tokens_exact's rule): lower case,
    leading and trailing punctuation stripped, so casing and punctuation are free."""
    return [t for t in (x.strip(PUNCT).lower() for x in s.split()) if t]


def user_message(transcript: str, material: list[str]) -> str:
    """The pre-registered user message."""
    return ("Context:\n" + "\n".join(material) + "\n\nCandidate identifiers: " + ", ".join(context_terms(material))
            + "\n\nTranscript: " + transcript)


def messages(transcript: str, material: list[str]) -> list[dict]:
    return [{"role": "system", "content": PROMPT.read_text().strip()},
            {"role": "user", "content": user_message(transcript, material)}]


def find_from(haystack: str, needle: str, start: int) -> int:
    """The first occurrence at or after `start`: exact, else case-insensitive; -1."""
    if not needle:
        return -1
    i = haystack.find(needle, start)
    if i < 0:
        i = haystack.lower().find(needle.lower(), start)
    return i


@dataclass
class Parsed:
    result: CorrectionResult
    invalid: list[dict] = field(default_factory=list)  # corrections whose original text is not in the transcript
    error: str | None = None


def parse_reply(transcript: str, reply_text: str | None, error: str | None = None) -> Parsed:
    """The CorrectionResult a model reply gives (pure; the checker re-runs it)."""
    if error is not None or reply_text is None:
        return Parsed(CorrectionResult(transcript, transcript, []), error=error or "no reply")
    try:
        data = json.loads(reply_text)
        corrected = data["corrected"]
        raw = data["corrections"]
        if not isinstance(corrected, str) or not isinstance(raw, list) or not all(
                isinstance(c, dict) and isinstance(c.get("original_text"), str)
                and isinstance(c.get("corrected_text"), str) for c in raw):
            raise TypeError("not the schema")
    except (ValueError, KeyError, TypeError) as e:
        return Parsed(CorrectionResult(transcript, transcript, []), error=f"unusable reply: {type(e).__name__}: {e}")
    corrections, invalid = [], []
    opos = cpos = 0
    for c in raw:
        o, n = c["original_text"], c["corrected_text"]
        i = find_from(transcript, o, opos)
        if i < 0:
            invalid.append({"original_text": o, "corrected_text": n})
            continue
        j = find_from(corrected, n, cpos)
        cspan = (j, j + len(n)) if j >= 0 else (-1, -1)
        corrections.append(Correction((i, i + len(o)), cspan, transcript[i:i + len(o)], n, 1.0, "context"))
        opos = i + len(o)
        if j >= 0:
            cpos = j + len(n)
    return Parsed(CorrectionResult(transcript, corrected, corrections), invalid)


def additions(result: CorrectionResult) -> list[str]:
    """The pre-registered check: every token of the corrected text must be a
    token of the transcript or of a valid correction's corrected text
    (punctuation and casing are free). Returns the tokens that are neither."""
    allowed = set(exact_tokens(result.original))
    for c in result.corrections:
        allowed.update(exact_tokens(c.corrected_text))
    return [t for t in exact_tokens(result.corrected) if t not in allowed]


def applied(result: CorrectionResult) -> str:
    """The transcript with the valid corrections applied (non-overlapping, in order)."""
    out, pos = [], 0
    for c in sorted(result.corrections, key=lambda c: c.original_span[0]):
        a, b = c.original_span
        if a < pos:
            continue
        out.append(result.original[pos:a])
        out.append(c.corrected_text)
        pos = b
    out.append(result.original[pos:])
    return "".join(out)


def unrecorded_changes(result: CorrectionResult) -> int:
    """Token positions where the model's text differs from the transcript
    with its own corrections applied (T1 exact tokens; an edit distance)."""
    a, b = exact_tokens(applied(result)), exact_tokens(result.corrected)
    prev = list(range(len(b) + 1))
    for i in range(1, len(a) + 1):
        cur = [i] + [0] * len(b)
        for j in range(1, len(b) + 1):
            cur[j] = min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (a[i - 1] != b[j - 1]))
        prev = cur
    return prev[len(b)]


def word_growth(result: CorrectionResult) -> list[dict]:
    """Corrections whose corrected text has more words than their original (for review)."""
    return [{"original_text": c.original_text, "corrected_text": c.corrected_text} for c in result.corrections
            if len(tokens_words(c.corrected_text)) > len(tokens_words(c.original_text))]


class ContextualPass:
    """A DomainErrorCorrector for one context group, calling the model once
    per transcript. `last` keeps the raw reply and timing for the export."""

    def __init__(self, material: list[str], client: llm.Client | None = None):
        self.material = list(material)
        self.client = client or llm.Client(retries=0)
        self.last: dict = {}

    def call(self, transcript: str) -> dict:
        """One model call: the raw reply text or the error, and its wall time."""
        t0 = time.perf_counter()
        text, err, usage, finish = None, None, {}, None
        try:
            reply = self.client.chat(messages(transcript, self.material), MAX_TOKENS, SCHEMA)
            text, usage, finish = reply.text, reply.usage, reply.finish_reason
        except llm.LlmError as e:
            err = f"LlmError: {e}"[:300]
        return {"reply": text, "error": err, "usage": usage, "finish_reason": finish,
                "secs": time.perf_counter() - t0}

    def correct(self, transcript: str) -> CorrectionResult:
        t0 = time.perf_counter()
        self.last = self.call(transcript)
        parsed = parse_reply(transcript, self.last["reply"], self.last["error"])
        self.last["parsed"] = parsed
        self.last["secs_total"] = time.perf_counter() - t0
        return parsed.result


def corrector(material: list[str], workspace: list[str] | None = None, client=None) -> ContextualPass:
    """The bench's factory (T5 reads no workspace vocabulary)."""
    return ContextualPass(material, client)
