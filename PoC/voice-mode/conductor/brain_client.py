# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor's side of the brain protocol (../brain/brain.py).

    POST {brain}/v1/brain/events
    {"name": "Harbor",
     "events": [{"type": "conversation_start"},
                {"type": "user",   "text": "which repositories are here?"},
                {"type": "talker", "text": "Let me check.", "interrupted": false},
                {"type": "note",   "text": "...", "status": "spoken"}]}
    -> {"note": "There are five: ..." | null, "raw": "<agent reply>", "elapsed": 4.2}

One request at a time: the brain is one agent session, and a new prompt
cancels the one in flight. Events that happen while a request runs are sent
with the next one. `note: null` means the brain has nothing to add.
"""

import asyncio
import time


def base_url(url):
    url = url.rstrip("/")
    return url[:-3] if url.endswith("/v1") else url


class BrainClient:
    def __init__(self, url, name):
        self.url = base_url(url)
        self.name = name
        self._session = None

    async def _http(self):
        import aiohttp

        if self._session is None:
            self._session = aiohttp.ClientSession()
        return self._session

    async def check(self):
        import aiohttp

        session = await self._http()
        try:
            async with session.get(self.url + "/v1/models", timeout=aiohttp.ClientTimeout(total=3)) as r:
                return r.status == 200
        except Exception:
            return False

    async def send(self, events, on_first=None):
        """on_first(t): called when the response's first bytes (its headers) arrive.
        The brain answers in one piece today, so that is also when it is done."""
        import aiohttp

        session = await self._http()
        started = time.time()
        async with session.post(self.url + "/v1/brain/events", json={"name": self.name, "events": events},
                                timeout=aiohttp.ClientTimeout(total=900)) as r:
            if on_first is not None:
                on_first(time.time())
            if r.status == 404:
                raise RuntimeError(f"{self.url} has no /v1/brain/events: start the brain from this "
                                   "worktree (PoC/voice-mode/brain/run.sh)")
            if r.status != 200:
                raise RuntimeError(f"brain {r.status}: {(await r.text())[:200]}")
            body = await r.json()
        body.setdefault("elapsed", time.time() - started)
        return body

    async def close(self):
        if self._session:
            await self._session.close()


class FakeBrainClient:
    """For tests: scripted replies, with a delay."""

    def __init__(self, replies, delay=0.5):
        self.replies = list(replies)
        self.delay = delay
        self.requests = []

    async def check(self):
        return True

    async def send(self, events, on_first=None):
        self.requests.append(events)
        await asyncio.sleep(self.delay)
        if on_first is not None:
            on_first(time.time())
        note = self.replies.pop(0) if self.replies else None
        return {"note": note, "raw": note or "NOTHING", "elapsed": self.delay}

    async def close(self):
        pass
