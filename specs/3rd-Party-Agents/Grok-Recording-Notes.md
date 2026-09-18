---
title: Grok CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-10
---

# Grok CLI

xAI's `grok` coding CLI. This document focuses on Agent Harbor's SSH
remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

## Tools

- **`run_terminal_command`** — the shell-execution tool.

## Remote Sessions (SSH)

**Status: GREEN on both the native-TUI path (Linux) and ACP.**

- **Native TUI (Linux, ptrace execve-supervisor):** `grok` is **static-pie linked**
  (`file …/libexec/grok/grok` → "static-pie linked"), so `LD_PRELOAD` cannot load the
  command-trace shim into it. Instead `ah` launches grok under an external **ptrace
  execve-supervisor** (`ah agent static-supervise`, spec
  [Static-Binary-Command-Interception.md](../Static-Binary-Command-Interception.md)):
  it follows grok's Nix-wrapper/`bwrap` launch chain to the static ELF, traps grok's
  own `execve` at the kernel boundary, consults the same M20 per-command allowlist
  (`AllowlistMatchConsume`), and rewrites the matched shell-tool exec to
  `ah agent record --passthrough` — routing the whole `sh -c '…'` (builtin write
  included) to the remote command-exec daemon. In a real run 403 execs were caught
  and exactly 1 routed; the marker + daemon nonce land on the real remote FS.
- **ACP (per-command allowlist):** Grok runs as an ACP server; a proxy-env fix
  (milestone R1) makes its provider traffic reach the local MITM and its declared
  terminal command routes to the remote command-exec daemon.

The supervisor path is gated strictly (LD_PRELOAD-immune binary AND remote routing
AND allowlist mode); dynamically-linked agents keep the byte-identical `LD_PRELOAD`
path. Provider MITM for grok is via `HTTP(S)_PROXY` (grok is static-pie); the M20
allowlist also removed grok's earlier launch hang (launcher/relaunch run local).

## Known Limitations

**None blocking on Linux.** grok-native and grok-ACP are both green.

Residual (not needed for remote command routing, so not blocking): because the
supervisor rewrites `execve` at the ptrace boundary rather than injecting an
in-process shim, grok does **not** get **in-process AgentHarborFS file-syscall
interposition** (`--agentharborfs` overlay/snapshot for grok's _own_ direct file I/O) or
the **sudo-broker absolute-path** `LD_PRELOAD` hardening fallback. Providing those
would require injecting the static shim into grok (the
[SBI-M1..M3](../Static-Binary-Command-Interception.md) substrate exists but is not
wired for this), and neither is required for the shell-tool command routing that the
remote-session matrix exercises. **macOS/aarch64:** the supervisor is x86_64-Linux
only; see the spec.
