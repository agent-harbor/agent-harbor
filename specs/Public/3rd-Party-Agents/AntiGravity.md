# Antigravity (GUI) — Integration Notes

## Overview

- Website: <https://antigravity.google.com>
- Version tested: 2.2.1
- Short description: Antigravity is an agentic GUI manager and desktop application powered by Gemini 3. It runs an Electron-based frontend shell and launches a local programmatic `language_server` backend that exposes a conversation-driver API.

### Task start-up commands

Canonical invocations for starting tasks with the Antigravity GUI launcher:

- Direct prompt:
  ```bash
  ah antigravity "Implement new auth module"
  ```
- Specifying model (pro, flash, flash_lite):
  ```bash
  ah antigravity --model pro "Refactor core loop"
  ```

### Window Isolation and Project Routing

Antigravity operates as a single-instance Electron application. Multiple workspaces/branches cannot run as separate GUI instances due to Electron's singleton locks. Instead, Agent Harbor achieves isolation by scoping conversations to a dedicated project UUID:

- A per-branch JSON configuration is registered under `~/.gemini/config/projects/<project-uuid>.json`.
- The workspace directory is mapped inside `~/.gemini/projects.json`.
- Prompt delivery is routed specifically to the isolated project ID.

### Session continuation (conversation resume)

Surfaced conversations list historical turns in the side panel of the GUI. Standard TUI/CLI resume commands (`ah session prompt`) target the specific conversation UUID dynamically via the local HTTP `/_agentapi/` service.

### Where are chat sessions stored?

Antigravity stores nothing under `~/.antigravity`. Both the GUI and the `agy`
CLI share the Gemini home:

- `~/.gemini/antigravity-cli/conversations/<id>.db` — SQLite trajectory store
  (authoritative; opaque protobuf payloads)
- `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`
  — plain-text transcript mirror, which is what Agent Harbor parses

See [AntiGravity Session File Format](../../Research/AntiGravity-Session-File-Format.md)
for the full derivation.

### How to run the agent with a set of MCP servers?

MCP configurations translate into the global `~/.gemini/config/mcp_config.json` file. The local language server automatically reads and registers them upon starting up.

### Credentials

Authentication is Google Account OAuth, performed in the Antigravity desktop
shell or by running `agy` once and signing in. The resulting token is stored at
`~/.gemini/antigravity-cli/antigravity-oauth-token` as
`{"auth_method": "...", "token": "..."}`.

There is no API-key environment variable: the `agy` binary exposes no
`AGY_API_KEY`. `GEMINI_DIR` relocates the whole state directory, and is how
Agent Harbor projects a managed home.
