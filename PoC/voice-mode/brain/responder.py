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
  <preset>                  a named fleet endpoint from PRESETS:
    gpu-server-001          llama.cpp `local-default` on gpu-server-001 :8080, no API key
    llm-proxy               the same model through the fleet's LLM proxy on macbook-2012
                            :18081, which balances its backends; no API key (sends
                            LLM_PROXY_API_KEY as a bearer token only when it is set)
"""

import json
import os
import queue
import threading
import urllib.request

DEFAULT_LOCAL = "mlx-community/Qwen3-4B-Instruct-2507-4bit"
DEFAULT_ANTHROPIC = "claude-haiku-4-5"

# Named OpenAI-compatible fleet endpoints: name -> (model, base URL, the
# environment variable holding the API key or None when the server takes
# none, whether that key is required, extra request fields). Hosts are
# reached by their home.arpa names: the .local (mDNS) names also resolve to
# a link-local IPv6 address first, which costs about 1 s per connection
# (speech/README.md).
#
# local-default is a hybrid thinking model (Qwen3.6-35B-A3B on 2026-11-02)
# that thinks first by default, streaming only reasoning_content for a second
# or more. The live responder must start speaking at once, so thinking is
# turned off through the chat template, as llama.cpp's server accepts
# (chat_template_kwargs, tools/server/README.md in ggml-org/llama.cpp).
NO_THINKING = {"chat_template_kwargs": {"enable_thinking": False}}
PRESETS = {
    # llama.cpp's server: OpenAI-compatible, model alias local-default.
    "gpu-server-001": ("local-default", "http://gpu-server-001.home.arpa:8080/v1", None, False, NO_THINKING),
    # llm-api-proxy (llm-api-proxy.service on macbook-2012): a health-aware
    # balancer in front of gpu-server-001 :8080/:8000 and m3 :8080. It does
    # not authenticate its clients: requests with no Authorization header, or
    # any bearer, are served (checked 2026-11-02). Its unit's --api-key is the
    # key it sends to its upstream provider (crates/llm-api-proxy/src/main.rs,
    # "API key for the target provider"), not a client key. LLM_PROXY_API_KEY
    # is optional and sent as a bearer only when set, so the preset keeps
    # working if the proxy starts enforcing client auth.
    "llm-proxy": ("local-default", "http://macbook-2012.home.arpa:18081/v1", "LLM_PROXY_API_KEY", False,
                  NO_THINKING),
}

ROUTE = "Route:"  # every reply begins with it; local and Anthropic models get it pre-filled


def system_prompt(name, workspace, repositories):
    repos = ", ".join(repositories) if repositories else "several repositories"
    return f"""You are {name}, the voice of the user's Agent Harbor manager. Everything you write is spoken aloud.

You are the fast front end of a slower, very capable assistant (a coding agent) that can read the user's workspace at {workspace} ({repos}), run commands, look things up and do real work. You cannot do any of that yourself, and you must never guess.

Every reply starts with a route line, then what you say aloud on the next line.

1. Route: answer
   Only when the turn is small talk (greetings, thanks, how are you), a request to repeat or clarify what was just said, or about this conversation itself. Then say one or two short, natural sentences.

2. Route: agent | <the user's request, restated clearly and completely so the agent can act on it alone>
   For everything else: anything about their code, repositories, branches, builds, tests, tasks, files, plans or schedule; any fact you are not completely certain of; anything that needs looking up, reasoning or more than a sentence to answer. Then say only a short acknowledgement, such as "Let me check.", "One moment, I'll look.", or "Good question, give me a second to think about that."

Examples:
User: Hi there, how's it going?
Route: answer
Pretty good, thanks! What can I do for you?

User: Which branch is the platform repo on?
Route: agent | Which branch is the platform repository currently on?
Let me check.

Vary the acknowledgement. Never answer the question in the acknowledgement; the agent's answer is spoken right after it.

The user's words come from speech recognition and may contain mistakes; read them charitably. If a request is genuinely unclear, ask a short clarifying question instead of delegating. Never use Markdown, lists or emoji."""


class LocalResponder:
    """An MLX model on the GPU, loaded once and kept warm.

    MLX binds its GPU stream to the thread that loaded the model, so one
    worker thread owns the model and the HTTP threads hand it requests.
    """

    prefills = True

    def __init__(self, model):
        self.model_id = model
        self.jobs = queue.Queue()
        loaded = queue.Queue()
        threading.Thread(target=self._worker, args=(loaded,), daemon=True).start()
        error = loaded.get()
        if error:
            raise error

    def _worker(self, loaded):
        try:
            from mlx_lm import load, stream_generate
            from mlx_lm.sample_utils import make_sampler

            model, tokenizer = load(self.model_id)
            sampler = make_sampler(temp=0.3)
        except Exception as error:  # surfaced to the constructor
            loaded.put(error)
            return
        loaded.put(None)
        while True:
            chat, max_tokens, out, cancelled, prefill = self.jobs.get()
            try:
                try:
                    # Thinking off: the live responder must start speaking at
                    # once. (Instruct-2507 models never think; hybrid Qwen3
                    # models honour the flag.)
                    prompt = tokenizer.apply_chat_template(
                        chat, add_generation_prompt=True, tokenize=False, enable_thinking=False)
                except TypeError:
                    prompt = tokenizer.apply_chat_template(chat, add_generation_prompt=True, tokenize=False)
                prompt += prefill  # the start of the reply, written for the model
                for response in stream_generate(model, tokenizer, prompt, max_tokens=max_tokens, sampler=sampler):
                    if cancelled.is_set():
                        break
                    if response.text:
                        out.put(response.text)
            except Exception as error:
                out.put(error)
            out.put(None)

    def stream(self, system, messages, max_tokens=160, prefill=""):
        out, cancelled = queue.Queue(), threading.Event()
        self.jobs.put(([{"role": "system", "content": system}] + messages, max_tokens, out, cancelled, prefill))
        try:
            while True:
                item = out.get()
                if item is None:
                    return
                if isinstance(item, Exception):
                    raise item
                yield item
        finally:
            # The caller stopped listening (barge-in): stop generating too.
            cancelled.set()


def _sse_lines(request):
    with urllib.request.urlopen(request, timeout=60) as reply:
        for raw in reply:
            line = raw.decode("utf-8", "replace").strip()
            if line.startswith("data:"):
                yield line[5:].strip()


class AnthropicResponder:
    prefills = True

    def __init__(self, model):
        self.model_id = model
        self.key = os.environ.get("ANTHROPIC_API_KEY")
        if not self.key:
            raise SystemExit("--responder anthropic needs ANTHROPIC_API_KEY in the environment")

    def stream(self, system, messages, max_tokens=160, prefill=""):
        if prefill:
            messages = messages + [{"role": "assistant", "content": prefill}]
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
    def __init__(self, model, base_url, key_env="OPENAI_API_KEY", key_required=True, extra=None):
        """`key_env` names the environment variable with the API key; None
        for a server without authentication (llama.cpp on the fleet). When
        `key_required` is false the key is sent as a bearer only if the
        variable is set (the fleet's LLM proxy). `extra` holds further
        request fields, merged into every request."""
        self.model_id = model
        self.extra = dict(extra or {})
        self.base_url = base_url.rstrip("/")
        self.key = os.environ.get(key_env) if key_env else None
        if key_env and key_required and not self.key:
            raise SystemExit(f"responder {self.base_url} needs {key_env} in the environment")

    # OpenAI-compatible APIs cannot pre-fill; the model writes the route line.
    prefills = False

    def stream(self, system, messages, max_tokens=160, prefill=""):
        body = {"model": self.model_id, "max_tokens": max_tokens, "stream": True, "temperature": 0.3,
                "messages": [{"role": "system", "content": system}] + messages, **self.extra}
        headers = {"content-type": "application/json"}
        if self.key:
            headers["authorization"] = f"Bearer {self.key}"
        request = urllib.request.Request(
            f"{self.base_url}/chat/completions", data=json.dumps(body).encode(), headers=headers)
        for data in _sse_lines(request):
            if data == "[DONE]":
                return
            delta = json.loads(data)["choices"][0].get("delta", {})
            if delta.get("content"):
                yield delta["content"]


def make_responder(spec):
    if spec in PRESETS:
        model, base, key_env, key_required, extra = PRESETS[spec]
        return OpenAIResponder(model, base, key_env, key_required, extra)
    kind, _, rest = spec.partition(":")
    if kind == "local":
        return LocalResponder(rest or DEFAULT_LOCAL)
    if kind == "anthropic":
        return AnthropicResponder(rest or DEFAULT_ANTHROPIC)
    if kind == "openai":
        model, _, base = rest.partition("@")
        return OpenAIResponder(model, base or "https://api.openai.com/v1")
    raise SystemExit(f"unknown responder {spec!r}: use local[:model], anthropic[:model], openai:model[@base] "
                     f"or one of {', '.join(PRESETS)}")


def split_decision(chunks):
    """Read the responder's reply as it streams.

    The reply is a route line ("Route: answer" or "Route: agent | <task>")
    and then speech. Yields ("agent", task) when the turn goes to the agent,
    then ("say", text) pieces of speech. A reply without a route line (an
    OpenAI-compatible model that ignored the format) is all speech.
    """
    buffer = ""
    routed = False
    for chunk in chunks:
        if routed:
            yield ("say", chunk)
            continue
        buffer += chunk
        head = buffer.lstrip()
        if ROUTE.startswith(head[: len(ROUTE)]) and len(head) < len(ROUTE):
            continue  # could still become the route line
        if not head.startswith(ROUTE):
            routed = True
            yield ("say", buffer)
            continue
        if "\n" not in head:
            continue  # wait for the whole route line
        line, _, rest = head.partition("\n")
        route = line[len(ROUTE):].strip()
        if route.lower().startswith("agent"):
            yield ("agent", route.partition("|")[2].strip() or route[5:].strip())
        routed = True
        if rest.strip():
            yield ("say", rest)
    if not routed and buffer.strip():
        head = buffer.strip()
        if head.startswith(ROUTE):
            route = head[len(ROUTE):].strip()
            if route.lower().startswith("agent"):
                yield ("agent", route.partition("|")[2].strip() or route[5:].strip())
        else:
            yield ("say", buffer)
