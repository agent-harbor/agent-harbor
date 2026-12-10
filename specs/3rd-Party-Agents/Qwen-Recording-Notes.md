---
title: Qwen Code — Remote-Session Integration
status: Draft
last_updated: 2026-12-10
---

# Qwen Code

Alibaba's `qwen-code` coding agent (a `gemini-cli` fork, invoked as `qwen`). This
document focuses on Agent Harbor's SSH remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

## Provider

Qwen's production provider is **Alibaba Cloud Model Studio / DashScope** (the
"Qwen Coding Plan" subscription), reached over an **OpenAI-compatible** endpoint:

- Hosts: the regional DashScope hosts (`dashscope`, `dashscope-intl`, `dashscope-us`
  `.aliyuncs.com`) under `/compatible-mode/v1/{chat/completions,completions,responses}`,
  and the Coding Plan hosts (`coding[-intl].dashscope.aliyuncs.com`), whose base URL in
  Qwen Code 0.23.4 is `/v1` (`/v1/chat/completions`)
- Without a base URL, Qwen Code 0.23.4 uses `https://dashscope.aliyuncs.com/compatible-mode/v1`;
  Qwen OAuth was discontinued on 2026-04-15 and 0.23.4 refuses it. Through the remote LLM
  proxy a Qwen Code account is a key and its endpoint
  ([Remote-LLM-Proxy-Goose-Qwen-Copilot.md](../Remote-LLM-Proxy-Goose-Qwen-Copilot.md),
  decision Q54)

Because it is OpenAI-compatible, tool calls arrive as OpenAI `tool_calls` (or, for
the Responses shape, `function_call`), and — importantly — as **streaming SSE
deltas** (`choices[].delta.tool_calls[].function.arguments` fragments keyed by
`index`), which the proxy reassembles before extracting the command.

## Remote Sessions (SSH)

**Status: ACP green on Linux and gated off on macOS. Native TUI not verified since qwen-code 0.14.5 and gated off on every OS since 2026-11-08.**

The status is what the real-agent cells of `crates/ah-cli/tests/remote_agent_matrix.rs`
measure. A cell starts its agent only where `real_agent_launch_is_hermetic` lists that
agent, launch shape and OS as shown hermetic; everywhere else it records a tracked skip
that names the issue under [Known Limitations](#known-limitations). For Qwen the list
holds the ACP launch on Linux only, as `only_launches_shown_hermetic_run_real_agents`
asserts.

- **Native TUI (proxy-driven allowlist):** like `gemini-cli`, `qwen-code` relaunches
  its Node runtime and forks local probe helpers at launch. The proxy extracts the
  declared shell command from the streaming tool-call deltas and inserts it into
  the server-owned allowlist before the response reaches the agent; the
  command-trace shim routes only that command to the remote command-exec daemon,
  and the launch-internal execs run locally. The green that
  `remote_agent_matrix_qwen_native_tui_lands_on_real_remote_fs` records in its doc
  comment was measured with qwen-code 0.14.5.
- **ACP (per-command allowlist):** Qwen runs as an ACP server and its declared
  terminal command is added to the allowlist so the shim routes it (milestone R2).
  On Linux (`nixos-ci-bare-001`) `remote_agent_matrix_qwen_real_agent_over_ssh`
  passed three runs out of three inside a network namespace with only loopback and
  three out of three outside it (2026-11-25), and `e2e_qwen_question_round_trip`
  passed three out of three inside the namespace (2026-11-27), with every DashScope
  connect redirected to the capture.

## Known Limitations

Both are tracked in the open issue
[`remote_agent_matrix` real-agent cells fail on macOS](../../issues/2026-11-03-remote-agent-matrix-real-agent-cells-fail-on-macos-each-for-a-missing-agent-credential-or-provider-setting.org),
which records why the real-agent cells are gated and the evidence for each agent.

- **macOS: neither path runs.** The ACP launch is listed as hermetic on Linux only.
  On macOS (2026-11-08) the marker cell, under a sandbox profile that denied every
  non-loopback connect, saw the agent's `node` connect to non-loopback `*:443` hosts, and
  that run has not been repeated since the capture began redirecting every address
  a routed host resolves to. No native-TUI launch is listed on any OS.
- **Native TUI: not verified with the dev shell's qwen-code 0.23.4** (`qwen-default`
  in `nix/agent-versions.nix`). A record of 2026-10-23, which the issue links, has
  the cell exiting 1 intermittently in full `ah-cli` runs on Linux, and since
  2026-11-08 it has been a tracked skip on every OS: no native-TUI launch has been
  shown hermetic.
