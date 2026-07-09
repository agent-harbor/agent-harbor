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

**Status: GREEN over ACP. Native-TUI routing is architecturally impossible on the
shipped binary — see the limitation below. Use ACP for remote sessions.**

- **ACP (per-command allowlist):** Grok runs as an ACP server; a proxy-env fix
  (milestone R1) makes its provider traffic reach the local MITM, and its declared
  terminal command is routed to the remote command-exec daemon. This is the
  supported, green path.

### Limitation — native TUI (static-pie binary)

The shipped `grok` binary is **static-pie linked** (verified:
`file …/libexec/grok/grok` → "static-pie linked"). The `LD_PRELOAD` command-trace
shim **cannot load into a static-pie executable**, so it can interpose grok's
dynamic *children* but **not grok's own exec** of its shell tool.

The M20 proxy-driven allowlist *did* remove grok's earlier native launch hang — its
`grok-launcher` / relaunch execs now match nothing and run locally, so grok's
static-pie `HTTP(S)_PROXY` reaches the local MITM directly and grok completes a
turn in ~9 s with loopback-only provider sockets. But routing the actual
filesystem mutation remains impossible:

- grok's `run_terminal_command` performs the write via a **shell builtin**
  (`printf … > 'marker.txt'`) — there is **no `exec`** for the shim to intercept, so
  the write lands **locally**.
- The only interceptable child exec (`cat marker.txt`) neither mutates the
  filesystem nor matches the full compound-command allowlist entry.

Resolving native-TUI remote routing for grok would require a **dynamically-linked
grok build** (into which the shim can be preloaded). Until then, grok's remote
sessions run over ACP.
