# Grok Build 1.0.77 — hook capture observations

Recorded 2026-12-04 on a Linux workstation. **Real `grok` binary, scripted
model**: `$GROK_HOME/config.toml` (`registration.config.toml`) routes
`grok-4.7` to Agent Harbor's scenario mock (`llm-api-proxy test-server
--agent-type grok`, Responses API, `env_key = "XAI_API_KEY"` with a dummy key),
the same shape `crates/ah-agents/src/grok.rs` writes. The operator is not
signed in to Grok on this host (no `~/.grok/auth.json`; a private-home probe
printed `Not signed in`).

## Setup that worked

- `GROK_HOME=<tmp>/home/.grok`; hooks in `$GROK_HOME/hooks/agent-harbor.json`
  (`registration.hooks.json`, Claude shape). No trust step was needed for the
  user-level hooks directory.
- `grok -p "<prompt>" -m grok-4.7 --always-approve --output-format streaming-json </dev/null`.

## Events observed

`SessionStart` (`source: "new"`), `UserPromptSubmit`, `PreToolUse` x2,
`PostToolUse` (allowed call only), `Stop` (`reason: "end_turn"`),
`SessionEnd` (`reason: "shutdown"`), and a **second** `Stop`
(`reason: "shutdown"`, `Stop.shutdown.json`) after `SessionEnd`.
Registered but not fired: `PostToolUseFailure`, `PermissionRequest`,
`PermissionDenied`, `Notification`.

## Payload shape

Not Claude-identical. Each payload carries Grok's own camelCase fields
(`hookEventName` with a snake_case value such as `"pre_tool_use"`, `sessionId`,
`toolName`, `toolInput`, `toolUseId`, `transcriptPath`, `workspaceRoot`,
`permissionMode`, `timestamp`, `toolInputTruncated`, `toolResult`, ...) **and**
Claude-compatible aliases (`hook_event_name: "PreToolUse"`, `session_id`,
`tool_name`, `tool_input`, `tool_use_id`, `transcript_path`, `permission_mode`).
The tool name is Grok's native `run_terminal_command`, not `Bash`.
`transcriptPath` percent-encodes the workspace path.

## Exit 2 on PreToolUse

- The tool did **not** run.
- The model received `Hook denied: <stderr>` as the call's `function_call_output`.
- The session continued and exited 0.

## Hook environment

`GROK_HOOK_EVENT=pre_tool_use`, `GROK_HOOK_NAME=global/agent-harbor:pre_tool_use[0].hooks[0]`,
`GROK_SESSION_ID`, `GROK_WORKSPACE_ROOT`, `GROK_HOME`, `CLAUDE_PROJECT_DIR`.
