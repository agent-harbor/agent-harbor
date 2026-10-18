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

For a managed task, Agent Harbor launches `agy` with `--new-project` and
`--add-dir <workspace>`. AntiGravity does not infer an active workspace from
the process working directory; omitting either flag leaves headless tools
unable to address task files. The task-scoped Gemini settings also set
`toolPermission` to `always-proceed`, because `agy --print` has no interactive
reader for an approval prompt.

AntiGravity rejects active workspace paths containing dot-prefixed components.
REST-provisioned worktrees therefore use the visible
`~/AgentHarborWorkspaces` cache by default. Deployments can override this with
the absolute, non-hidden `AH_ANTIGRAVITY_WORKSPACE_CACHE_HOME` path. This
override applies only to AntiGravity workspace provisioning and cleanup; other
agents retain the configured workspace provider cache. Explicit overrides must
have no dot-prefixed component anywhere. For the default cache, the resolved
home is the Agent Harbor isolation boundary, so the visibility check applies to
the application-owned `AgentHarborWorkspaces` suffix; hidden components in the
trusted home prefix do not make the workspace path invalid.

Scenario-driven file edits use AntiGravity's native `write_to_file` tool. The
proxy derives and confines the target to the absolute active workspace declared
by the live request, rather than trusting the source workspace that existed
before REST provisioning. A missing or invalid live workspace fails the edit
instead of falling back to a host command.

### Window Isolation and Project Routing

Antigravity operates as a single-instance Electron application. Multiple workspaces/branches cannot run as separate GUI instances due to Electron's singleton locks. Instead, Agent Harbor achieves isolation by scoping conversations to a dedicated project UUID:

- A per-branch JSON configuration is registered under `~/.gemini/config/projects/<project-uuid>.json`.
- The workspace directory is mapped inside `~/.gemini/projects.json`.
- Prompt delivery is routed specifically to the isolated project ID.

### Session continuation (conversation resume)

Surfaced conversations list historical turns in the side panel of the GUI. Standard TUI/CLI resume commands (`ah session prompt`) target the specific conversation UUID dynamically via the local HTTP `/_agentapi/` service.

The `agy` CLI resumes a conversation only by ID (`--conversation=<id>`), from its `conversations/<id>.db` store. Agent Harbor does not write that store, so a time-travel restore or a resumed dormant session cannot resume `agy`: the forker declares AntiGravity `stateless` and restores it by prompt replay, with a warning (see [Agent-Time-Travel.md](../Agent-Time-Travel.md), "Restarting the agent from a SessionMoment", and [AntiGravity Session File Format](../../docs/research/AntiGravity-Session-File-Format.md), "Forks").

### Where are chat sessions stored?

Antigravity stores nothing under `~/.antigravity`. Both the GUI and the `agy`
CLI share the Gemini home:

- `~/.gemini/antigravity-cli/conversations/<id>.db` — SQLite trajectory store
  (authoritative; opaque protobuf payloads)
- `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`
  — plain-text transcript mirror, which is what Agent Harbor parses

See [AntiGravity Session File Format](../../docs/research/AntiGravity-Session-File-Format.md)
for the full derivation.

### How to run the agent with a set of MCP servers?

MCP configurations translate into the global `~/.gemini/config/mcp_config.json` file. The local language server automatically reads and registers them upon starting up.

### Credentials

Authentication is Google Account OAuth, performed in the Antigravity desktop
shell or by running `agy` once and signing in. The resulting token is stored at
`~/.gemini/antigravity-cli/antigravity-oauth-token` in the structured OAuth
shape written by `agy`:

```json
{
  "auth_method": "consumer",
  "token": {
    "access_token": "...",
    "token_type": "Bearer",
    "refresh_token": "...",
    "expiry": "2099-01-01T00:00:00Z"
  }
}
```

The observed `auth_method` values are `consumer` and `gcp`; the usable access
token is `token.access_token`, not a string-valued top-level `token`.

There is no API-key environment variable: the `agy` binary exposes no
`AGY_API_KEY`. `GEMINI_DIR` relocates the whole state directory, and is how
Agent Harbor projects a managed home.
