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

**Status: ACP green on Linux and gated off on macOS. Native TUI gated off on every OS since 2026-11-08.**

The status is what the real-agent cells of `crates/ah-cli/tests/remote_agent_matrix.rs`
measure. A cell starts its agent only where `real_agent_launch_is_hermetic` lists that
agent, launch shape and OS as shown hermetic; everywhere else it records a tracked skip
that names the 2026-11-03 issue linked under [Known Limitations](#known-limitations). For Qwen the list
holds the ACP launch on Linux only, as `only_launches_shown_hermetic_run_real_agents`
asserts.

- **Native TUI (proxy-driven allowlist):** like `gemini-cli`, `qwen-code` relaunches
  its Node runtime and forks local probe helpers at launch. The proxy extracts the
  declared shell command from the streaming tool-call deltas and inserts it into
  the server-owned allowlist before the response reaches the agent; the
  command-trace shim routes only that command to the remote command-exec daemon,
  and the launch-internal execs run locally. Its cell is
  `remote_agent_matrix_qwen_native_tui_lands_on_real_remote_fs`; see
  [Known Limitations](#known-limitations).
- **ACP (per-command allowlist):** Qwen runs as an ACP server and its declared
  terminal command is added to the allowlist so the shim routes it (milestone R2).
  On Linux, `remote_agent_matrix_qwen_real_agent_over_ssh` passed three runs out of
  three on `nixos-ci-bare-001` inside a network namespace with only loopback and
  three out of three outside it (2026-11-25), and `e2e_qwen_question_round_trip`
  passed three out of three inside such a namespace (2026-11-27), with every
  DashScope connect redirected to the capture.

## Known Limitations

The first two are tracked in the open issue
[`remote_agent_matrix` real-agent cells fail on macOS](../../issues/2026-11-03-remote-agent-matrix-real-agent-cells-fail-on-macos-each-for-a-missing-agent-credential-or-provider-setting.org),
which records why the real-agent cells are gated and the evidence for each agent.

- **macOS: neither path runs.** The ACP launch is listed as hermetic on Linux only.
  On macOS (2026-11-08) the marker cell ran under a sandbox profile that denied
  every non-loopback connect; the profile refused the agent's `node` connects to
  non-loopback `*:443` hosts, and the cell failed. That run has not been repeated
  since the capture began redirecting every address a routed host resolves to. No
  native-TUI launch is listed on any OS.
- **Native TUI: gated off on every OS since 2026-11-08.** Its cell records a
  tracked skip instead of running, because no native-TUI launch has been shown
  hermetic. The green its doc comment records was measured with qwen-code 0.14.5.
  With the dev shell's 0.23.4 (`qwen-default` in `nix/agent-versions.nix`), its runs
  on record were on Linux, before the gate. It passed, but exited 1 intermittently
  in a full `ah-cli` run (2026-10-23; the issue links that record).
- **Under host load:** the ACP marker cell is among the 167 `ah-cli` tests,
  including the Claude Code, Codex, Cursor and Goose real-agent cells, that failed on a
  clean `agents` tree on the loaded shared host `nixos-ci-bare-003` (2026-11-26).
  No cause has been investigated; see the open issue
  [140 `ah-cli` tests fail on a clean agents tree](../../issues/2026-11-17-140-ah-cli-tests-fail-on-a-clean-agents-tree-on-nixos-ci-bare-002.org).
