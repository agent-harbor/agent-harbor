# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The model the brief writer, reader and grader call.

The PoC's own fleet endpoint: llama.cpp's OpenAI-compatible server on
gpu-server-001, the live responder's `gpu-server-001` preset
(../brain/responder.py, PRESETS). It takes no API key, so nothing here reads
a key, a Keychain item or an agent's login. The settings are fixed for
reproducibility (preregistration/judging.md, "Model and settings"):
temperature 0, top_p 1, a fixed seed, thinking off, not streamed.

llama.cpp's server documents these request fields, including `seed`,
`response_format` with a JSON schema, and `chat_template_kwargs`:
https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md
"""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field

DEFAULT_BASE = "http://gpu-server-001.home.arpa:8080"
MODEL = "local-default"
SEED = 1234
# Thinking off, as the responder preset sends (NO_THINKING there).
FIXED = {"temperature": 0, "top_p": 1, "seed": SEED, "stream": False,
         "chat_template_kwargs": {"enable_thinking": False}}


class LlmError(RuntimeError):
    """The endpoint failed or answered with something that is not a reply."""


@dataclass
class Reply:
    text: str
    finish_reason: str | None
    usage: dict = field(default_factory=dict)
    secs: float = 0.0


class Client:
    """A minimal OpenAI-compatible chat client with the fixed settings.

    `transport` (request body -> response dict) is injectable so the writer's
    tests can run without the endpoint; by default it POSTs to `base`.
    """

    def __init__(self, base: str = DEFAULT_BASE, timeout: float = 600.0, retries: int = 2, transport=None):
        self.base = base.rstrip("/")
        self.timeout = timeout
        self.retries = retries
        self.transport = transport or self._post

    def _post(self, body: dict) -> dict:
        request = urllib.request.Request(f"{self.base}/v1/chat/completions", data=json.dumps(body).encode(),
                                         headers={"content-type": "application/json"})
        with urllib.request.urlopen(request, timeout=self.timeout) as reply:
            return json.load(reply)

    def chat(self, messages: list[dict], max_tokens: int, json_schema: dict | None = None) -> Reply:
        """One completion. Connection failures and 5xx answers are retried
        (`retries` times, 5 s apart): they are the endpoint's, not the
        model's. A reply without a message is an LlmError."""
        body = {"model": MODEL, "messages": messages, "max_tokens": max_tokens, **FIXED}
        if json_schema is not None:
            body["response_format"] = {"type": "json_schema",
                                       "json_schema": {"name": "reply", "schema": json_schema, "strict": True}}
        last: Exception | None = None
        for attempt in range(self.retries + 1):
            t0 = time.monotonic()
            try:
                data = self.transport(body)
            except urllib.error.HTTPError as error:
                if error.code < 500:
                    raise LlmError(f"HTTP {error.code}: {error.read()[:300]!r}") from error
                last = error
            except (urllib.error.URLError, TimeoutError, ConnectionError) as error:
                last = error
            else:
                try:
                    choice = data["choices"][0]
                    text = choice["message"]["content"] or ""
                except (KeyError, IndexError, TypeError) as error:
                    raise LlmError(f"no message in the reply: {str(data)[:300]}") from error
                return Reply(text=text, finish_reason=choice.get("finish_reason"), usage=data.get("usage", {}),
                             secs=time.monotonic() - t0)
            if attempt < self.retries:
                time.sleep(5)
        raise LlmError(f"endpoint failed after {self.retries + 1} attempts: {last}")

    def props(self) -> dict:
        """The server's model path and build (GET /props), recorded with a run."""
        try:
            with urllib.request.urlopen(f"{self.base}/props", timeout=30) as reply:
                data = json.load(reply)
        except (urllib.error.URLError, TimeoutError, ConnectionError, ValueError) as error:
            return {"error": str(error)}
        return {"model_path": data.get("model_path"), "build_info": data.get("build_info"),
                "total_slots": data.get("total_slots")}
