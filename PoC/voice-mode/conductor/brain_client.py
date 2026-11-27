# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The conductor's side of the brain protocol (../brain/brain.py; README.md,
"The brain protocol").

    POST {brain}/v1/brain/events
    {"id": "c1-3", "name": "Harbor", "stream": true,
     "amends": "c1-2", "change": "differs",          (optional: supersede c1-2)
     "events": [{"type": "conversation_start"},
                {"type": "user",   "text": "which repositories are here?"},
                {"type": "talker", "text": "Let me check.", "interrupted": false},
                {"type": "note",   "text": "...", "status": "spoken"}]}
    -> NDJSON, one event per line as it happens:
       {"event": "accepted", "id", "t", "amends"?: {"id", "state"}}
       {"event": "working",  "id", "t", "tool", "kind"?, "status"}     (0 or more)
       {"event": "note",     "id", "t", "note"}                       (the finding, if any)
       {"event": "done",     "id", "t", "status", "note", "raw", "elapsed", ...}

    POST {brain}/v1/brain/cancel {"id": "c1-2"} -> {"id", "state", "cancelled"}

One request at a time normally: the brain is one agent session. An amend
does not queue: the brain stops the request it supersedes. `note: null`
means the brain has nothing to add (or the request was superseded).
"""

import asyncio
import json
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

    async def send(self, events, on_first=None, on_event=None, request_id=None, amends=None, change=None):
        """Send one request; return its final ("done") body.

        on_first(t): called when the response's first bytes (its headers) arrive.
        on_event(event, t): called for every streamed event as it arrives.
        A brain that predates streaming answers in one JSON piece; that body
        is returned as is (and passed to on_event as a "done" event).
        """
        import aiohttp

        session = await self._http()
        started = time.time()
        body = {"name": self.name, "events": events, "stream": True}
        if request_id is not None:
            body["id"] = request_id
        if amends is not None:
            body["amends"] = amends
            body["change"] = change
        done = None
        async with session.post(self.url + "/v1/brain/events", json=body,
                                timeout=aiohttp.ClientTimeout(total=900)) as r:
            if on_first is not None:
                on_first(time.time())
            if r.status == 404:
                raise RuntimeError(f"{self.url} has no /v1/brain/events: start the brain from this "
                                   "worktree (PoC/voice-mode/brain/run.sh)")
            if r.status != 200:
                raise RuntimeError(f"brain {r.status}: {(await r.text())[:200]}")
            if "ndjson" not in r.headers.get("Content-Type", ""):
                done = dict(await r.json(), event="done")
                if on_event is not None:
                    on_event(done, time.time())
            else:
                async for line in r.content:
                    line = line.strip()
                    if not line:
                        continue
                    event = json.loads(line)
                    if on_event is not None:
                        on_event(event, time.time())
                    if event.get("event") == "done":
                        done = event
        if done is None:
            raise RuntimeError("the brain's stream ended without a done event")
        done.setdefault("elapsed", time.time() - started)
        return done

    async def verdict(self, transcript, decisions, timeout=120.0, open_items=(), item=None):
        """The call's final verdict (POST /v1/brain/verdict): {"status", "verdict", "elapsed", "error"?}.
        With `item`, the verdict of that item of an inbox call, asked in its own session."""
        body = {"name": self.name, "transcript": transcript, "decisions": decisions, "open": list(open_items)}
        if item is not None:
            body["item"] = item
        return await self._post("/v1/brain/verdict", body, timeout)

    async def item(self, n, brief, fresh, history=None, timeout=60.0):
        """An inbox call moves to item `n` (POST /v1/brain/item): its brief, in the
        same session (the long arm) or a fresh one (the reset arm)."""
        return await self._post("/v1/brain/item", {"n": n, "brief": brief, "fresh": bool(fresh),
                                                   "history": history}, timeout)

    async def prepare_session(self, timeout=60.0):
        """A fresh session made ahead for the next item (POST /v1/brain/session)."""
        return await self._post("/v1/brain/session", {}, timeout)

    async def _post(self, path, body, timeout):
        import aiohttp

        session = await self._http()
        async with session.post(self.url + path, json=body, timeout=aiohttp.ClientTimeout(total=timeout)) as r:
            if r.status != 200:
                raise RuntimeError(f"brain {r.status}: {(await r.text())[:200]}")
            return await r.json()

    async def cancel(self, request_id):
        import aiohttp

        session = await self._http()
        async with session.post(self.url + "/v1/brain/cancel", json={"id": request_id},
                                timeout=aiohttp.ClientTimeout(total=10)) as r:
            return await r.json()

    async def close(self):
        if self._session:
            await self._session.close()


class FakeBrainClient:
    """For tests: scripted replies, with a delay."""

    def __init__(self, replies, delay=0.5, verdict=None):
        self.replies = list(replies)
        self.delay = delay
        self.requests = []
        self.verdict_reply = verdict  # the verdict text, or an exception to raise
        self.verdicts = []  # what verdict() was asked with
        self.items = []  # what item() was told: {"n", "brief", "fresh", "history"}
        self.prepared = 0  # sessions prepared ahead
        self.closed = False

    async def item(self, n, brief, fresh, history=None, timeout=60.0):
        self.items.append({"n": n, "brief": brief, "fresh": bool(fresh), "history": history})
        return {"status": "completed", "session": f"fake-{len(self.items)}", "elapsed": 0.0}

    async def prepare_session(self, timeout=60.0):
        self.prepared += 1
        return {"status": "completed", "session": f"spare-{self.prepared}", "elapsed": 0.0}

    async def verdict(self, transcript, decisions, timeout=120.0, open_items=(), item=None):
        self.verdicts.append({"transcript": transcript, "decisions": decisions, "open": list(open_items),
                              "item": item})
        await asyncio.sleep(min(self.delay, 0.05))
        if isinstance(self.verdict_reply, BaseException):
            raise self.verdict_reply
        return {"status": "completed", "verdict": self.verdict_reply or "", "elapsed": 0.05}

    async def check(self):
        return True

    async def send(self, events, on_first=None, on_event=None, request_id=None, amends=None, change=None):
        self.requests.append(events)
        await asyncio.sleep(self.delay)
        if on_first is not None:
            on_first(time.time())
        note = self.replies.pop(0) if self.replies else None
        done = {"event": "done", "id": request_id, "status": "completed", "note": note, "raw": note or "NOTHING",
                "elapsed": self.delay}
        if on_event is not None:
            if note:
                on_event({"event": "note", "id": request_id, "note": note}, time.time())
            on_event(done, time.time())
        return done

    async def cancel(self, request_id):
        return {"id": request_id, "state": "unknown", "cancelled": False}

    async def close(self):
        self.closed = True
