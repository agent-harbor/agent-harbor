---
title: Grok CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-09
---

# Grok CLI

xAI's `grok` coding CLI. This document focuses on Agent Harbor's SSH
remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

## Tools

- **`run_terminal_command`** — the shell-execution tool.

## Remote Sessions (SSH)

**Status: GREEN over ACP. The native-TUI path is blocked at the shim-injection
layer — see [Known Limitations](#known-limitations). Use ACP for remote sessions.**

- **ACP (per-command allowlist):** Grok runs as an ACP server; a proxy-env fix
  (milestone R1) makes its provider traffic reach the local MITM, and its declared
  terminal command is routed to the remote command-exec daemon. This is the
  supported, green path.

## Known Limitations

### Native TUI — fails at the shim-injection layer (static-pie binary)

The native-TUI integration is a stack of layers, each depending on the ones below
it: **runtime compatibility → shim injection (`LD_PRELOAD`) → provider MITM →
command routing & allowlist → remote command execution → recording**. Grok fails at
**shim injection**, which cascades into every layer above it that relies on
interposing grok's own process.

The shipped `grok` binary is **static-pie linked** (verified:
`file …/libexec/grok/grok` → "static-pie linked"). `LD_PRELOAD` cannot load a shared
object into a static-pie executable, so **neither** the command-trace shim **nor**
the AgentFS interpose shim can be injected into the grok process. The shims can
still interpose grok's *dynamically-linked children*, but not grok's own syscalls
or its own exec of its shell tool.

Downstream functionality that is consequently **unavailable on grok-native**
(everything that depends on interposing grok's own process):

- **Command routing & per-command allowlist** — grok's declared tool command is
  never rewritten to the remote command-exec daemon. Concretely, its
  `run_terminal_command` performs the filesystem write via a **shell builtin**
  (`printf … > 'marker.txt'`), for which there is no `exec` to intercept even in a
  child, so the write lands **locally**; the only interceptable child
  (`cat marker.txt`) neither mutates the FS nor matches the allowlist entry.
- **AgentFS file-syscall interposition** — the `--agentfs` overlay / snapshot /
  branch semantics for grok's *own* file I/O cannot be provided (that overlay is
  delivered by the injected AgentFS shim).
- **`connect`-redirect + process-scoped CA injection** — grok cannot use the
  shim's provider-redirect path; it falls back to the `HTTP(S)_PROXY` env-var
  redirect instead (which does work for grok, so provider MITM itself is intact —
  the M20 allowlist also removed grok's earlier launch hang: its `grok-launcher` /
  relaunch execs now run locally and grok completes a turn in ~9 s, loopback-only).
- **Sudo-broker absolute-path interception** — the `LD_PRELOAD` hardening fallback
  that catches an agent exec'ing `/usr/bin/sudo` directly is not armed for grok.

**Resolution (planned, Linux):** rather than requiring a dynamically-linked grok
build, inject the command-trace shim via a **ptrace suspended-start bootstrap** so
it becomes resident inside static-pie grok and the existing exec-rewrite routes
grok's shell tool. See
[Static-Binary-Command-Interception.md](../Static-Binary-Command-Interception.md).
**Mitigation today:** the **ACP path** does not rely on interposing grok's own
process — Agent Harbor executes the tool calls itself — so grok-ACP is green and is
the supported remote-session path.
