---
title: Gemini CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-09
---

# Gemini CLI

Google's `gemini-cli` coding agent (invoked as `gemini`). This document focuses
on how Gemini integrates with Agent Harbor's SSH remote-session model; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md) for the
underlying mechanisms.

## Tools

- **`run_shell_command`** — the shell-execution tool. Arguments carry the command
  string; this is the tool whose command Agent Harbor routes to the remote host.

## Remote Sessions (SSH)

**Status: GREEN (native TUI, proxy-driven allowlist).**

Gemini is the canonical case the M20 proxy-driven per-command allowlist was
designed for. At launch, `gemini-cli` **re-execs its own Node runtime** and forks
several **local-only hardware/environment probe helpers**. Under the old
"route-everything" model those bootstrap execs were wrongly routed to the remote
host, collapsing the launch.

Under the allowlist model the LLM-API MITM proxy extracts the model's declared
`run_shell_command` from the response and inserts it into the server-owned
allowlist **before** the response reaches the agent (happens-before). The
`LD_PRELOAD` command-trace shim then routes **only** the matched tool command to
the remote command-exec daemon; the runtime relaunch and probe helpers match
nothing and run **locally**. The declared tool command lands on the real remote
filesystem.

## Known Limitations

**None blocking.** Gemini clears every native-TUI layer — runtime, shim injection,
provider MITM, command routing & allowlist, remote execution, and recording.

One protocol fact worth recording (not a defect): `gemini-cli`'s `--acp` server
speaks the **native Gemini API protocol, not ACP**, so there is no ACP integration
path — instead the proxy serves the native Gemini wire (milestone M15). The
native-TUI path is the supported and green integration, so there is no ACP fallback
if a future native-layer regression appears.
