#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Regenerate the ah-active-proxy wire fixtures in this directory.

No recorded provider capture is checked into the repository, so these
fixtures reproduce each provider's documented wire shape: event names and
order, field order, compact or spaced separators, raw UTF-8, and the extra
fields real streams carry (`obfuscation`, `sequence_number`, `service_tier`,
`thoughtSignature`, thinking `signature_delta`, usage-only chunks). Gemini
SSE uses CRLF delimiters; the repository stores text with LF, so the tests
apply CRLF at load time. The JSON and SSE fixture of each format describe the
same response so the tests can assert cross-transport equivalence, and
`fixtures_deserialize_through_provider_sdk_types` validates every OpenAI and
Anthropic payload through the provider SDK types llm-api-proxy depends on.

Sources:
- https://platform.openai.com/docs/api-reference/chat-streaming
- https://platform.openai.com/docs/api-reference/responses-streaming
- https://docs.anthropic.com/en/docs/build-with-claude/streaming
- https://ai.google.dev/api/generate-content

Usage: python3 generate_fixtures.py [output-directory]
"""

import json
import os
import sys

OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))
os.makedirs(OUT, exist_ok=True)

FRAG = [4, 7, 3, 9, 5, 11, 2, 6, 8, 1, 10]


def fragments(text):
    out, i, k = [], 0, 0
    while i < len(text):
        n = FRAG[k % len(FRAG)]
        out.append(text[i : i + n])
        i += n
        k += 1
    return out


def compact(v):
    return json.dumps(v, ensure_ascii=False, separators=(",", ":"))


def write(name, text):
    with open(os.path.join(OUT, name), "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


SHELL_ARGS = compact(
    {
        "command": ["bash", "-lc", 'ls -la src && grep -rn "TODO" src | head -20'],
        "workdir": "/workspace/app",
        "timeout_ms": 120000,
    }
)
WRITE_PATH = "/workspace/app/src/greeting.rs"
WRITE_CONTENT = 'pub fn greet(name: &str) -> String {\n    format!("Héllo, {name} ✓")\n}\n'
WRITE_ARGS = compact({"file_path": WRITE_PATH, "content": WRITE_CONTENT})
TEXT = ["I'll inspect", " the sources and", " add the greeting helper."]

# ---------------------------------------------------------------- OpenAI Chat
CHAT_ID = "chatcmpl-CKq8vT3nWm2YxR7pLd4sHf9aJ1bZe"
CREATED = 1759305600
MODEL = "qwen3-coder-plus"


def chat_chunk(choices, usage=None, obfuscation="kP"):
    return {
        "id": CHAT_ID,
        "object": "chat.completion.chunk",
        "created": CREATED,
        "model": MODEL,
        "service_tier": "default",
        "system_fingerprint": "fp_7b4e2c91d8",
        "choices": choices,
        "usage": usage,
        "obfuscation": obfuscation,
    }


def chat_delta(delta, finish=None):
    return {"index": 0, "delta": delta, "logprobs": None, "finish_reason": finish}


CHAT_USAGE = {
    "prompt_tokens": 4127,
    "completion_tokens": 131,
    "total_tokens": 4258,
    "prompt_tokens_details": {"cached_tokens": 3968, "audio_tokens": 0},
    "completion_tokens_details": {
        "reasoning_tokens": 0,
        "audio_tokens": 0,
        "accepted_prediction_tokens": 0,
        "rejected_prediction_tokens": 0,
    },
}
CHAT_CALLS = [
    ("call_Qw3PnVb8XkT2rM5sLd9hJf1Z", "shell", SHELL_ARGS),
    ("call_H7cLz2QmVn4Rk8TsWy1pBx6D", "write_file", WRITE_ARGS),
]


def sse_data(obj):
    return "data: " + compact(obj) + "\n\n"


def chat_sequential():
    events = [chat_chunk([chat_delta({"role": "assistant", "content": "", "refusal": None})])]
    for t in TEXT:
        events.append(chat_chunk([chat_delta({"content": t})]))
    for idx, (cid, name, args) in enumerate(CHAT_CALLS):
        events.append(
            chat_chunk(
                [
                    chat_delta(
                        {
                            "tool_calls": [
                                {
                                    "index": idx,
                                    "id": cid,
                                    "type": "function",
                                    "function": {"name": name, "arguments": ""},
                                }
                            ]
                        }
                    )
                ]
            )
        )
        for frag in fragments(args):
            events.append(
                chat_chunk(
                    [chat_delta({"tool_calls": [{"index": idx, "function": {"arguments": frag}}]})]
                )
            )
    events.append(chat_chunk([chat_delta({}, "tool_calls")]))
    events.append(chat_chunk([], CHAT_USAGE, obfuscation="x"))
    return "".join(sse_data(e) for e in events) + "data: [DONE]\n\n"


def chat_interleaved():
    events = [chat_chunk([chat_delta({"role": "assistant", "content": None, "refusal": None})])]
    for idx, (cid, name, _) in enumerate(CHAT_CALLS):
        events.append(
            chat_chunk(
                [
                    chat_delta(
                        {
                            "tool_calls": [
                                {
                                    "index": idx,
                                    "id": cid,
                                    "type": "function",
                                    "function": {"name": name, "arguments": ""},
                                }
                            ]
                        }
                    )
                ]
            )
        )
    a, b = fragments(CHAT_CALLS[0][2]), fragments(CHAT_CALLS[1][2])
    step = 0
    while a or b:
        calls = []
        # Every third chunk carries fragments of both calls in one array,
        # in reverse index order.
        if step % 3 == 2 and a and b:
            calls.append({"index": 1, "function": {"arguments": b.pop(0)}})
            calls.append({"index": 0, "function": {"arguments": a.pop(0)}})
        elif (step % 2 == 0 and a) or not b:
            calls.append({"index": 0, "function": {"arguments": a.pop(0)}})
        else:
            calls.append({"index": 1, "function": {"arguments": b.pop(0)}})
        events.append(chat_chunk([chat_delta({"tool_calls": calls})]))
        step += 1
    events.append(chat_chunk([chat_delta({}, "tool_calls")]))
    events.append(chat_chunk([], CHAT_USAGE, obfuscation="x"))
    return "".join(sse_data(e) for e in events) + "data: [DONE]\n\n"


def chat_json():
    body = {
        "id": CHAT_ID,
        "object": "chat.completion",
        "created": CREATED,
        "model": MODEL,
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "".join(TEXT),
                    "refusal": None,
                    "tool_calls": [
                        {
                            "id": cid,
                            "type": "function",
                            "function": {"name": name, "arguments": args},
                        }
                        for cid, name, args in CHAT_CALLS
                    ],
                    "annotations": [],
                },
                "logprobs": None,
                "finish_reason": "tool_calls",
            }
        ],
        "usage": CHAT_USAGE,
        "service_tier": "default",
        "system_fingerprint": "fp_7b4e2c91d8",
    }
    return json.dumps(body, ensure_ascii=False, indent=2) + "\n"


write("openai_chat_tools.sse", chat_sequential())
write("openai_chat_tools.json", chat_json())
write("openai_chat_interleaved.sse", chat_interleaved())

# ----------------------------------------------------------- OpenAI Responses
RESP_ID = "resp_68dd3a1f5e0c8191b7a2c4d6e8f0a1b30c9d2e4f6a8b0c1d"
RS_ID = "rs_68dd3a1fe3d48191a0b1c2d3e4f5a6b70c9d2e4f6a8b0c1d"
MSG_ID = "msg_68dd3a20417c8191b2c3d4e5f6a7b8c90c9d2e4f6a8b0c1d"
FC1 = ("fc_68dd3a20a6f48191c3d4e5f6a7b8c9d00c9d2e4f6a8b0c1d", "call_V2mK8pQ4sX7nR1tY5wZ9bC3d", "shell", SHELL_ARGS)
PLAN_ARGS = compact(
    {
        "explanation": "Add the helper, then run the tests.",
        "plan": [
            {"step": "Add greet() in src/greeting.rs", "status": "in_progress"},
            {"step": "Run cargo test", "status": "pending"},
        ],
    }
)
FC2 = ("fc_68dd3a21091c8191d4e5f6a7b8c9d0e10c9d2e4f6a8b0c1d", "call_N6hJ2rT8vL4pQ0sW3yB7cF1g", "update_plan", PLAN_ARGS)
PATCH = (
    "*** Begin Patch\n*** Add File: src/greeting.rs\n"
    "+pub fn greet(name: &str) -> String {\n"
    '+    format!("Héllo, {name} ✓")\n'
    "+}\n*** End Patch\n"
)
CTC = ("ctc_68dd3a21735c8191e5f6a7b8c9d0e1f20c9d2e4f6a8b0c1d", "call_T9kP3wM6xR0vN2sQ8zD4fH5j", "apply_patch", PATCH)
ENCRYPTED = "gAAAAABo3ToiQ2h5bGxvLXJlYXNvbmluZy1ibG9iLWVuY3J5cHRlZC1wYXlsb2Fk"

RESP_USAGE = {
    "input_tokens": 9241,
    "input_tokens_details": {"cached_tokens": 8960},
    "output_tokens": 412,
    "output_tokens_details": {"reasoning_tokens": 192},
    "total_tokens": 9653,
}


def resp_meta(status, output, usage):
    return {
        "id": RESP_ID,
        "object": "response",
        "created_at": CREATED,
        "status": status,
        "background": False,
        "error": None,
        "incomplete_details": None,
        "instructions": None,
        "max_output_tokens": None,
        "max_tool_calls": None,
        "model": "gpt-5-codex",
        "output": output,
        "parallel_tool_calls": True,
        "previous_response_id": None,
        "prompt_cache_key": "019a1f2e-7c4d-7b3a-9e8f-1a2b3c4d5e6f",
        "reasoning": {"effort": "medium", "summary": "auto"},
        "safety_identifier": None,
        "service_tier": "auto",
        "store": False,
        "temperature": 1.0,
        "text": {"format": {"type": "text"}, "verbosity": "medium"},
        "tool_choice": "auto",
        "tools": [],
        "top_logprobs": 0,
        "top_p": 1.0,
        "truncation": "disabled",
        "usage": usage,
        "user": None,
        "metadata": {},
    }


def reasoning_item():
    return {"id": RS_ID, "type": "reasoning", "summary": [], "encrypted_content": ENCRYPTED}


def message_item(status, text):
    content = [] if text is None else [{"type": "output_text", "annotations": [], "logprobs": [], "text": text}]
    return {"id": MSG_ID, "type": "message", "status": status, "content": content, "role": "assistant"}


def fc_item(fc, status, args):
    return {"id": fc[0], "type": "function_call", "status": status, "arguments": args, "call_id": fc[1], "name": fc[2]}


def ctc_item(status, text):
    return {"id": CTC[0], "type": "custom_tool_call", "status": status, "call_id": CTC[1], "input": text, "name": CTC[2]}


class Seq:
    def __init__(self):
        self.n = 0
        self.out = []

    def ev(self, ty, **fields):
        obj = {"type": ty, "sequence_number": self.n}
        obj.update(fields)
        self.n += 1
        self.out.append("event: " + ty + "\n" + "data: " + compact(obj) + "\n\n")


def responses_sequential():
    s = Seq()
    s.ev("response.created", response=resp_meta("in_progress", [], None))
    s.ev("response.in_progress", response=resp_meta("in_progress", [], None))
    s.ev("response.output_item.added", output_index=0, item={"id": RS_ID, "type": "reasoning", "summary": []})
    s.ev("response.output_item.done", output_index=0, item=reasoning_item())
    s.ev("response.output_item.added", output_index=1, item=message_item("in_progress", None))
    part0 = {"type": "output_text", "annotations": [], "logprobs": [], "text": ""}
    s.ev("response.content_part.added", item_id=MSG_ID, output_index=1, content_index=0, part=part0)
    for t in TEXT:
        s.ev("response.output_text.delta", item_id=MSG_ID, output_index=1, content_index=0, delta=t, logprobs=[], obfuscation="Zq")
    full = "".join(TEXT)
    s.ev("response.output_text.done", item_id=MSG_ID, output_index=1, content_index=0, text=full, logprobs=[])
    s.ev("response.content_part.done", item_id=MSG_ID, output_index=1, content_index=0, part=dict(part0, text=full))
    s.ev("response.output_item.done", output_index=1, item=message_item("completed", full))
    for oi, fc in ((2, FC1), (3, FC2)):
        s.ev("response.output_item.added", output_index=oi, item=fc_item(fc, "in_progress", ""))
        for frag in fragments(fc[3]):
            s.ev("response.function_call_arguments.delta", item_id=fc[0], output_index=oi, delta=frag, obfuscation="m3")
        s.ev("response.function_call_arguments.done", item_id=fc[0], name=fc[2], output_index=oi, arguments=fc[3])
        s.ev("response.output_item.done", output_index=oi, item=fc_item(fc, "completed", fc[3]))
    s.ev("response.output_item.added", output_index=4, item=ctc_item("in_progress", ""))
    for frag in fragments(PATCH):
        s.ev("response.custom_tool_call_input.delta", item_id=CTC[0], output_index=4, delta=frag, obfuscation="p")
    s.ev("response.custom_tool_call_input.done", item_id=CTC[0], output_index=4, input=PATCH)
    s.ev("response.output_item.done", output_index=4, item=ctc_item("completed", PATCH))
    output = [
        reasoning_item(),
        message_item("completed", full),
        fc_item(FC1, "completed", FC1[3]),
        fc_item(FC2, "completed", FC2[3]),
        ctc_item("completed", PATCH),
    ]
    s.ev("response.completed", response=resp_meta("completed", output, RESP_USAGE))
    return "".join(s.out)


def responses_interleaved():
    s = Seq()
    s.ev("response.created", response=resp_meta("in_progress", [], None))
    s.ev("response.output_item.added", output_index=0, item=fc_item(FC1, "in_progress", ""))
    s.ev("response.output_item.added", output_index=1, item=fc_item(FC2, "in_progress", ""))
    a, b = fragments(FC1[3]), fragments(FC2[3])
    while a or b:
        if b:
            s.ev("response.function_call_arguments.delta", item_id=FC2[0], output_index=1, delta=b.pop(0), obfuscation="m3")
        if a:
            s.ev("response.function_call_arguments.delta", item_id=FC1[0], output_index=0, delta=a.pop(0), obfuscation="m3")
    # The second call finishes first.
    s.ev("response.function_call_arguments.done", item_id=FC2[0], name=FC2[2], output_index=1, arguments=FC2[3])
    s.ev("response.output_item.done", output_index=1, item=fc_item(FC2, "completed", FC2[3]))
    s.ev("response.function_call_arguments.done", item_id=FC1[0], name=FC1[2], output_index=0, arguments=FC1[3])
    s.ev("response.output_item.done", output_index=0, item=fc_item(FC1, "completed", FC1[3]))
    output = [fc_item(FC1, "completed", FC1[3]), fc_item(FC2, "completed", FC2[3])]
    s.ev("response.completed", response=resp_meta("completed", output, RESP_USAGE))
    return "".join(s.out)


def responses_json():
    full = "".join(TEXT)
    output = [
        reasoning_item(),
        message_item("completed", full),
        fc_item(FC1, "completed", FC1[3]),
        fc_item(FC2, "completed", FC2[3]),
        ctc_item("completed", PATCH),
    ]
    return json.dumps(resp_meta("completed", output, RESP_USAGE), ensure_ascii=False, indent=2) + "\n"


write("openai_responses_tools.sse", responses_sequential())
write("openai_responses_tools.json", responses_json())
write("openai_responses_interleaved.sse", responses_interleaved())

# ---------------------------------------------------------- Anthropic Messages
MSG = "msg_01XyZ8kQ4mNpR7vT2wB5cD9f"
BASH = ("toolu_01Hq7VnK3mX9pL2rT6wY4zB8", "Bash", {"command": 'ls -la src && grep -rn "TODO" src | head -20', "description": "List sources and TODO markers"})
WRITE = ("toolu_01Rz4MpW8nQ2kV6tX1yC5sD3", "Write", {"file_path": WRITE_PATH, "content": WRITE_CONTENT})
THINK = "The user wants a greeting helper. List the sources first."
SIG = "EqQBCkYIBxgCKkBv0b3c2d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2c3d4"
ANTH_USAGE_START = {
    "input_tokens": 3,
    "cache_creation_input_tokens": 1847,
    "cache_read_input_tokens": 21054,
    "cache_creation": {"ephemeral_5m_input_tokens": 1847, "ephemeral_1h_input_tokens": 0},
    "output_tokens": 8,
    "service_tier": "standard",
}
ANTH_MODEL = "claude-sonnet-4-5-20250929"


def anth_ev(ty, obj):
    return "event: " + ty + "\ndata: " + compact(obj) + "\n\n"


def pretty_args(value):
    # partial_json streams use `": "` and `", "` separators.
    return json.dumps(value, ensure_ascii=False)


def anthropic_sse(tools, truncate_second=False):
    out = [
        anth_ev(
            "message_start",
            {
                "type": "message_start",
                "message": {
                    "model": ANTH_MODEL,
                    "id": MSG,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "stop_reason": None,
                    "stop_sequence": None,
                    "usage": ANTH_USAGE_START,
                },
            },
        )
    ]
    out.append(anth_ev("content_block_start", {"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}))
    out.append('event: ping\ndata: {"type": "ping"}\n\n')
    for frag in fragments(THINK):
        out.append(anth_ev("content_block_delta", {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": frag}}))
    out.append(anth_ev("content_block_delta", {"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": SIG}}))
    out.append(anth_ev("content_block_stop", {"type": "content_block_stop", "index": 0}))
    out.append(anth_ev("content_block_start", {"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}))
    for t in TEXT:
        out.append(anth_ev("content_block_delta", {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": t}}))
    out.append(anth_ev("content_block_stop", {"type": "content_block_stop", "index": 1}))
    for n, (tid, name, args) in enumerate(tools):
        index = 2 + n
        out.append(anth_ev("content_block_start", {"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": tid, "name": name, "input": {}}}))
        out.append(anth_ev("content_block_delta", {"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": ""}}))
        frags = fragments(pretty_args(args))
        if truncate_second and n == len(tools) - 1:
            frags = frags[: len(frags) // 2]
        for frag in frags:
            out.append(anth_ev("content_block_delta", {"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": frag}}))
        out.append(anth_ev("content_block_stop", {"type": "content_block_stop", "index": index}))
    stop = "max_tokens" if truncate_second else "tool_use"
    out.append(anth_ev("message_delta", {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 287}}))
    out.append(anth_ev("message_stop", {"type": "message_stop"}))
    return "".join(out)


def anthropic_json():
    body = {
        "id": MSG,
        "type": "message",
        "role": "assistant",
        "model": ANTH_MODEL,
        "content": [
            {"type": "thinking", "thinking": THINK, "signature": SIG},
            {"type": "text", "text": "".join(TEXT)},
        ]
        + [{"type": "tool_use", "id": tid, "name": name, "input": args} for tid, name, args in (BASH, WRITE)],
        "stop_reason": "tool_use",
        "stop_sequence": None,
        "usage": dict(ANTH_USAGE_START, output_tokens=287),
    }
    return compact(body)


write("anthropic_messages_tools.sse", anthropic_sse([BASH, WRITE]))
write("anthropic_messages_tools.json", anthropic_json())
write("anthropic_messages_max_tokens.sse", anthropic_sse([BASH, WRITE], truncate_second=True))

# ------------------------------------------------------------------- Gemini
GEM_ID = "hPbdaK6QM4GBz7IPkeaM4Qs"
GEM_MODEL = "gemini-2.5-pro"
GSHELL = ("run_shell_command", {"command": 'ls -la src && grep -rn "TODO" src | head -20', "description": "List sources and TODO markers"})
GWRITE = ("write_file", {"file_path": WRITE_PATH, "content": WRITE_CONTENT})
GSIG = "CiQB0e2Kb7Xn1dP4qR8sT2vW6yZ0aB3cD5eF7gH9iJ1kL3mN5oP7qR9sT1uV3wX5yZ7"
GEM_USAGE = {
    "promptTokenCount": 8123,
    "candidatesTokenCount": 96,
    "totalTokenCount": 8411,
    "cachedContentTokenCount": 7680,
    "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 8123}],
    "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 7680}],
    "thoughtsTokenCount": 192,
}
GEM_USAGE_PARTIAL = {
    "promptTokenCount": 8123,
    "totalTokenCount": 8123,
    "cachedContentTokenCount": 7680,
    "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 8123}],
    "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 7680}],
}


def gem(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ": "))


def gem_chunk(parts, finish=None, usage=GEM_USAGE_PARTIAL):
    cand = {"content": {"parts": parts, "role": "model"}, "index": 0}
    if finish:
        cand["finishReason"] = finish
    return {"candidates": [cand], "usageMetadata": usage, "modelVersion": GEM_MODEL, "responseId": GEM_ID}


def gemini_sse():
    chunks = [
        gem_chunk([{"text": TEXT[0] + TEXT[1]}]),
        gem_chunk([{"text": TEXT[2]}]),
        gem_chunk(
            [
                {"functionCall": {"name": GSHELL[0], "args": GSHELL[1]}, "thoughtSignature": GSIG},
                {"functionCall": {"name": GWRITE[0], "args": GWRITE[1]}},
            ]
        ),
        gem_chunk([{"text": ""}], finish="STOP", usage=GEM_USAGE),
    ]
    return "".join("data: " + gem(c) + "\n\n" for c in chunks)


def gemini_json():
    body = {
        "candidates": [
            {
                "content": {
                    "parts": [
                        {"text": "".join(TEXT)},
                        {"functionCall": {"name": GSHELL[0], "args": GSHELL[1]}, "thoughtSignature": GSIG},
                        {"functionCall": {"name": GWRITE[0], "args": GWRITE[1]}},
                    ],
                    "role": "model",
                },
                "finishReason": "STOP",
                "index": 0,
            }
        ],
        "usageMetadata": GEM_USAGE,
        "modelVersion": GEM_MODEL,
        "responseId": GEM_ID,
    }
    return json.dumps(body, ensure_ascii=False, indent=2) + "\n"


write("gemini_generate_content_tools.sse", gemini_sse())
write("gemini_generate_content_tools.json", gemini_json())
print("ok")
