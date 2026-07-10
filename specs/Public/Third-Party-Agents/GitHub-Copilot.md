---
title: GitHub Copilot CLI — Remote-Session Integration
status: Draft
last_updated: 2026-07-09
---

# GitHub Copilot CLI

GitHub's `github-copilot-cli` coding agent (invoked as `copilot`). This document
focuses on Agent Harbor's SSH remote-session integration; see
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).

## Remote Sessions (SSH)

**Status: ACP integration built; blocked at the session/auth layer in the hermetic
matrix (needs a real credential).**

Copilot runs as an ACP server. Agent Harbor implements the ACP `authenticate`
handshake it requires (milestone M14), so the integration path itself is in place.

## Known Limitations

### Fails at the ACP session/auth layer (real credential required)

For an ACP agent the integration stack is **ACP session & auth → command routing →
remote command execution → recording**. Copilot fails at the **session/auth**
layer: `github-copilot-cli` 1.0.40's ACP `session/new` requires a **real,
GitHub-validated credential**. The hermetic test matrix runs against synthetic
credentials, so no session can be established there — and because the session never
opens, the routing/execution layers above are **never reached** in that
environment.

Downstream consequence: none of the ACP tool-call routing can be exercised **in the
hermetic matrix** without live GitHub auth. This is an **access/credential
requirement, not a command-routing limitation** — a session established with a valid
GitHub credential exercises the same ACP tool-call routing to the remote
command-exec daemon as the other ACP agents. **Resolution:** supply a real GitHub
credential (outside the hermetic matrix).
