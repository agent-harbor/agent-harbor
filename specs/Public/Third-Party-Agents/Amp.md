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

**Status: BLOCKED — provider wire not yet emulated. The routing model itself is
viable; the blocker is amp's proprietary provider transport.**

The command-routing side is favourable: the real `amp-cli` is
**route-everything-viable** — it is a single Bun single-executable application that
does **not** relaunch its runtime and self-execs only benign, remote-safe probes
(`tmux`, `git`, `sqlite3`, `ps`), confirmed via `strace`. No allowlist gymnastics
are needed for amp's launch.

### Limitation — proprietary Rivet thread-actor provider wire

Amp does not talk to a standard chat-completions endpoint. Reverse-engineered by
driving the real `amp-cli` against a local capture, its provider protocol is:

- **Layer 0 (HTTP handshake, emulatable):**
  - `POST /api/internal?getUserInfo` → a user object whose email ends `@ampcode.com`
    (or set `AMP_EXECUTOR=1`) to unlock headless `-x` execution.
  - `POST /api/internal?loadPlugins` → a plugins array.
  - `POST /api/thread-actors` → a result carrying `threadId` / `wsToken` /
    `ownerUserId` / a numeric `threadVersion`.
- **Layer 1 (the blocker):** the agent loop then opens a **RivetKit gateway
  WebSocket** (Rivet thread-actor protocol) over which the actual model turn is
  driven.

Until the proxy emulates this RivetKit WebSocket wire, amp cannot complete a turn
in the hermetic test matrix. Amp exposes **no ACP server**, so there is no ACP
fallback. This is a substantial, self-contained follow-up (emulate the Rivet
gateway wire), independent of the SSH command-routing work.
