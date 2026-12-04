# Muse Code 1.4.15 — hook capture observations

<!-- cspell:words TRACEPARENT -->

Recorded 2026-12-04 on a Linux workstation. **Real `muse` binary, scripted
model**: `muse exec --base-url` pointed at Agent Harbor's scenario mock
(`llm-api-proxy test-server --agent-type muse`) with a dummy `META_API_KEY`
and the file credential backend, as `crates/ah-agents/src/muse.rs` launches
it. Agent Harbor never reads the operator's own Muse login (see that module).

## Setup that worked

- `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`,
  `XDG_CACHE_HOME`, `CODEX_HOME` and `CLAUDE_CONFIG_DIR` inside a fresh
  `mktemp -d`; `TBH_CREDENTIAL_BACKEND=file`.
- Hooks in `$XDG_CONFIG_HOME/muse/settings.json` (`registration.settings.json`):
  a `hooks` member in Claude Code's shape with Claude's **PascalCase** event
  names. They ran with no approval step (the workspace was trusted with
  `--trust-workspace`).
- `muse exec --base-url http://127.0.0.1:<port>/v1 --json --approval-mode never --approval-judge off --trust-workspace --disable-reminders --no-foreign-personal-context "<prompt>"`.

## Events observed

`SessionStart` (`source: "startup"`), `UserPromptSubmit`, `PreToolUse` x2,
`PostToolUse` (allowed call only), `Stop`, `SessionEnd` (`reason: "other"`).
Registered but not fired: `PostToolUseFailure`, `PermissionRequest`,
`Notification`.

## Payload shape

Claude-like snake_case (`hook_event_name`, `session_id`, `cwd`,
`permission_mode`, `tool_name`, `tool_input`, `tool_use_id`, `turn_id`) plus
`model` and `model_provider`. `transcript_path` is `null`. Tool name is
lowercase `bash`; `tool_input` has `command`, `description`, `workdir`.
`tool_response` in `PostToolUse` is a JSON document **serialized as a string**.

## Exit 2 on PreToolUse

- The tool did **not** run.
- The model received `tool blocked by hook: <stderr>` as the call's
  `function_call_output` (the `--json` stream shows the same text in a
  `tool.result` record).
- The run continued and exited 0.

## Hook environment

Scrubbed: `HOME`, `PATH`, `SHELL`, `TMPDIR`, `USER`, `LANG`, `MUSE_SESSION_ID`,
`MUSE_THREAD_ID`, `TRACEPARENT`; no `*_PROJECT_DIR` variable.
