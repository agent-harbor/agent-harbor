---
title: Qwen Code — Remote-Session Integration
status: Draft
last_updated: 2026-07-09
---

# Qwen Code

Alibaba's `qwen-code` coding agent (a `gemini-cli` fork, invoked as `qwen`). This
document focuses on Agent Harbor's SSH remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

## Provider

Qwen's production provider is **Alibaba Cloud Model Studio / DashScope** (the
"Qwen Coding Plan" subscription), reached over an **OpenAI-compatible** endpoint:

- Host: `coding.dashscope.aliyuncs.com` (and regional DashScope hosts)
- Path prefix: `/compatible-mode/v1/{chat/completions,completions,responses}`

Because it is OpenAI-compatible, tool calls arrive as OpenAI `tool_calls` (or, for
the Responses shape, `function_call`), and — importantly — as **streaming SSE
deltas** (`choices[].delta.tool_calls[].function.arguments` fragments keyed by
`index`), which the proxy reassembles before extracting the command.

## Remote Sessions (SSH)

**Status: GREEN on both the native-TUI path and the ACP path.**

- **Native TUI (proxy-driven allowlist):** like `gemini-cli`, `qwen-code` relaunches
  its Node runtime and forks local probe helpers at launch. The proxy extracts the
  declared shell command from the streaming tool-call deltas and inserts it into
  the server-owned allowlist before the response reaches the agent; the
  command-trace shim routes only that command to the remote command-exec daemon,
  and the launch-internal execs run locally.
- **ACP (per-command allowlist):** Qwen runs as an ACP server and its declared
  terminal command is added to the allowlist so the shim routes it (milestone R2).

## Known Limitations

**None.** Qwen clears every layer on both paths — native (runtime, shim injection,
provider MITM, command routing & allowlist, remote execution, recording) and ACP
(session/auth, command routing, remote execution). It is the only agent green on
both the native-TUI and ACP paths.
