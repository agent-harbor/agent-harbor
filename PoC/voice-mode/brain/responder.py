# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The live responder: a fast model in front of the agent.

specs/Voice-Channel.md ("Real-Time Manager Call Orchestration") splits a
voice call into a latency-optimised live responder that owns the spoken turn
and a slower, capable agent that does the work. The responder answers small
talk and conversation management itself; for anything that needs knowledge
or thought it says so at once ("Let me check.") and hands the request to the
agent, whose answer follows in the same spoken turn.

Backends (`--responder`):
  local[:<mlx model>]       MLX on Apple Silicon (default Qwen3-4B-Instruct-2507, 4-bit)
  anthropic[:<model>]       Anthropic Messages API, ANTHROPIC_API_KEY (default claude-haiku-4-5)
  openai:<model>[@<base>]   any OpenAI-compatible chat API, OPENAI_API_KEY
                            (e.g. openai:gemini-2.5-flash@https://generativelanguage.googleapis.com/v1beta/openai
                             with OPENAI_API_KEY set to a Gemini key)
"""

import json
import os
import urllib.request

DEFAULT_LOCAL = "mlx-community/Qwen3-4B-Instruct-2507-4bit"
DEFAULT_ANTHROPIC = "claude-haiku-4-5"

AGENT_TAG = "AGENT:"


def system_prompt(name, workspace, repositories):
    repos = ", ".join(repositories) if repositories else "several repositories"
    return f"""You are {name}, the voice of the user's Agent Harbor manager. Everything you write is spoken aloud.

You are the fast front end of a slower, very capable assistant (a coding agent) that can read the user's workspace at {workspace} ({repos}), run commands, look things up and do real work. You cannot do any of that yourself, and you must never guess.

For each user turn, decide:

1. Answer it yourself only when it is small talk (greetings, thanks, how are you), a request to repeat or clarify what was just said, or about this conversation itself. Reply in one or two short, natural spoken sentences.

2. Everything else goes to the agent: anything about their code, repositories, branches, builds, tests, tasks, files, plans or schedule; any fact you are not completely certain of; anything that needs looking up, reasoning or more than a sentence to answer. Then reply in exactly this form:
{AGENT_TAG} <the user's request, restated clearly and completely so the agent can act on it alone>
<one short spoken acknowledgement, such as "Let me check.", "One moment, I'll look.", "Good question, give me a second to think about that.">

Vary the acknowledgement. Never answer the question in the acknowledgement. The agent's answer will be spoken right after it.

The user's words come from speech recognition and may contain mistakes; read them charitably. If a request is genuinely unclear, ask a short clarifying question instead of delegating. Never use Markdown, lists or emoji."""


class LocalResponder:
    """An MLX model on the GPU; loaded once, kept warm."""

    def __init__(self, model):
        from mlx_lm import load

        self.model_id = model
        self.model, self.tokenizer = load(model)

    def stream(self, system, messages, max_tokens=160):
        from mlx_lm import stream_generate
        from mlx_lm.sample_utils import make_sampler

        chat = [{"role": "system", "content": system}] + messages
        try:
            # Thinking off: the live responder must start speaking at once.
            # (Instruct-2507 models never think; hybrid Qwen3 models honour this.)
            prompt = self.tokenizer.apply_chat_template(
                chat, add_generation_prompt=True, enable_thinking=False)
        except TypeError:
            prompt = self.tokenizer.apply_chat_template(chat, add_generation_prompt=True)
        for response in stream_generate(self.model, self.tokenizer, prompt, max_tokens=max_tokens,
                                        sampler=make_sampler(temp=0.3)):
            if response.text:
                yield response.text


def _sse_lines(request):
    with urllib.request.urlopen(request, timeout=60) as reply:
        for raw in reply:
            line = raw.decode("utf-8", "replace").strip()
            if line.startswith("data:"):
                yield line[5:].strip()


class AnthropicResponder:
    def __init__(self, model):
        self.model_id = model
        self.key = os.environ.get("ANTHROPIC_API_KEY")
        if not self.key:
            raise SystemExit("--responder anthropic needs ANTHROPIC_API_KEY in the environment")

    def stream(self, system, messages, max_tokens=160):
        body = {"model": self.model_id, "max_tokens": max_tokens, "stream": True, "system": system,
                "messages": messages, "temperature": 0.3}
        request = urllib.request.Request(
            "https://api.anthropic.com/v1/messages", data=json.dumps(body).encode(),
            headers={"x-api-key": self.key, "anthropic-version": "2023-06-01",
                     "content-type": "application/json"})
        for data in _sse_lines(request):
            event = json.loads(data)
            if event.get("type") == "content_block_delta":
                text = event.get("delta", {}).get("text")
                if text:
                    yield text


class OpenAIResponder:
    def __init__(self, model, base_url):
        self.model_id = model
        self.base_url = base_url.rstrip("/")
        self.key = os.environ.get("OPENAI_API_KEY")
        if not self.key:
            raise SystemExit("--responder openai needs OPENAI_API_KEY in the environment")

    def stream(self, system, messages, max_tokens=160):
        body = {"model": self.model_id, "max_tokens": max_tokens, "stream": True, "temperature": 0.3,
                "messages": [{"role": "system", "content": system}] + messages}
        request = urllib.request.Request(
            f"{self.base_url}/chat/completions", data=json.dumps(body).encode(),
            headers={"authorization": f"Bearer {self.key}", "content-type": "application/json"})
        for data in _sse_lines(request):
            if data == "[DONE]":
                return
            delta = json.loads(data)["choices"][0].get("delta", {})
            if delta.get("content"):
                yield delta["content"]


def make_responder(spec):
    kind, _, rest = spec.partition(":")
    if kind == "local":
        return LocalResponder(rest or DEFAULT_LOCAL)
    if kind == "anthropic":
        return AnthropicResponder(rest or DEFAULT_ANTHROPIC)
    if kind == "openai":
        model, _, base = rest.partition("@")
        return OpenAIResponder(model, base or "https://api.openai.com/v1")
    raise SystemExit(f"unknown responder {spec!r}: use local[:model], anthropic[:model] or openai:model[@base]")


def split_decision(chunks):
    """Read the responder's reply as it streams.

    Yields ("say", text) pieces of speech, and at most one ("agent", task)
    once the reply turns out to start with the AGENT tag; the speech after it
    is the acknowledgement.
    """
    buffer = ""
    decided = False
    for chunk in chunks:
        if decided:
            yield ("say", chunk)
            continue
        buffer += chunk
        stripped = buffer.lstrip()
        if not stripped:
            continue
        if AGENT_TAG.startswith(stripped[: len(AGENT_TAG)]) and len(stripped) < len(AGENT_TAG):
            continue  # could still become the tag
        if stripped.startswith(AGENT_TAG):
            if "\n" not in stripped:
                continue  # wait for the whole task line
            line, _, rest = stripped.partition("\n")
            yield ("agent", line[len(AGENT_TAG):].strip())
            decided = True
            if rest.strip():
                yield ("say", rest)
            continue
        decided = True
        yield ("say", buffer)
    if not decided and buffer.strip():
        stripped = buffer.strip()
        if stripped.startswith(AGENT_TAG):
            yield ("agent", stripped[len(AGENT_TAG):].strip())
        else:
            yield ("say", buffer)
