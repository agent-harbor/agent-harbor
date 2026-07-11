---
title: Amp CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-09
---

# Amp CLI

Sourcegraph's `amp-cli` coding agent (invoked as `amp`). This document focuses on
Agent Harbor's SSH remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

> **Packaging note.** Use `pkgs.amp-cli` (Sourcegraph agent, `bin/amp`, sourced from
> `nixpkgs-agents`), **not** `pkgs.amp` — the latter is an unrelated modal text
> editor that used to shadow the agent binary. `ah agent start --agent amp` now
> launches the real agent.

## Remote Sessions (SSH)

**Status: BLOCKED at the provider-MITM layer — the proxy does not yet emulate amp's
proprietary provider transport. Every layer below it is viable.**

The lower layers are favorable: amp runs on the host, and its **shim-injection**
and **command-routing** layers are sound — the real `amp-cli` is
**route-everything-viable**, a single Bun single-executable application that does
**not** relaunch its runtime and self-execs only benign, remote-safe probes
(`tmux`, `git`, `sqlite3`, `ps`), confirmed via `strace`. No allowlist gymnastics
are needed for amp's launch.

## Known Limitations

### Native TUI — fails at the provider-MITM layer (proprietary Rivet wire)

The native-TUI integration stacks **runtime → shim injection → provider MITM →
command routing & allowlist → remote command execution → recording**. Amp fails at
**provider MITM**: the proxy can intercept the connection but does not speak amp's
wire, so the agent never completes a model turn — and because no turn completes,
every layer above (command routing, remote execution, recording) is **never
reached**, even though each would work on its own.

Amp does not talk to a standard chat-completions endpoint. Reverse-engineered by
driving the real `amp-cli` against a local capture, its provider protocol is:

- **HTTP handshake (can be emulated):**
  - `POST /api/internal?getUserInfo` → a user object whose email ends `@ampcode.com`
    (or set `AMP_EXECUTOR=1`) to unlock headless `-x` execution.
  - `POST /api/internal?loadPlugins` → a plugins array.
  - `POST /api/thread-actors` → a result carrying `threadId` / `wsToken` /
    `ownerUserId` / a numeric `threadVersion`.
- **RivetKit gateway WebSocket (the blocker):** the agent loop then opens a
  **RivetKit gateway WebSocket** (Rivet thread-actor protocol) over which the actual
  model turn is driven. The proxy does not yet emulate this bidirectional wire.

**Resolution:** emulate the RivetKit gateway WebSocket wire in the proxy — a
substantial, self-contained follow-up, independent of the SSH command-routing work.
**No ACP fallback:** amp exposes **no ACP server**, so ACP cannot sidestep this the
way it does for grok.
