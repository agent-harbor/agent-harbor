# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Live checks against the cloud talkers; skipped without API keys."""

import asyncio
import os

import pytest

from talkers import GeminiTalker, openai_talker


async def ask(talker, text):
    await talker.connect()
    await talker.inject_text(text, role="user")
    seen = []
    async with asyncio.timeout(30):
        async for ev in talker.events():
            seen.append(ev)
            if ev.kind == "response_done":
                break
    await talker.close()
    return seen


@pytest.mark.skipif(not os.environ.get("OPENAI_API_KEY"), reason="OPENAI_API_KEY not set: OpenAI Realtime not tested live")
async def test_openai_realtime_live():
    seen = await ask(openai_talker("Answer in a few words."), "Say hello.")
    assert any(e.kind == "audio" for e in seen)
    assert "".join(e.text for e in seen if e.kind == "transcript").strip()


@pytest.mark.skipif(not (os.environ.get("GEMINI_API_KEY") or os.environ.get("GOOGLE_API_KEY")),
                    reason="GEMINI_API_KEY not set: Gemini Live not tested live")
async def test_gemini_live():
    seen = await ask(GeminiTalker(instructions="Answer in a few words."), "Say hello.")
    assert any(e.kind == "audio" for e in seen)
