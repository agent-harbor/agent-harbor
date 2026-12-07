# Kimi Code 2.5.3 — hook capture observations

Recorded 2026-12-04 on a Linux workstation. Real agent, **real model**
(`kimi-for-coding`).

## Setup that worked

- `KIMI_CODE_HOME=<tmp>/home/.kimi-code` and `HOME` in a fresh `mktemp -d`.
- `config.toml` (`registration.config.toml`): a `kimi-code` provider of type
  `anthropic` at `https://api.kimi.ai/coding` whose key is read from the
  environment variable named by `api_key_env`; the key is the Kimi Code
  membership key from the Agent Harbor account store
  (`~/.config/agent-harbor/credentials/keys/kimi/opencode.json`, read only).
  No key is stored in the registration file.
- Hooks: `[[hooks]]` tables with `event`, `matcher` (regex), `command`,
  `timeout` in the same `config.toml`. No trust step.
- `kimi -p "<prompt>" --output-format stream-json </dev/null`. (`-p` cannot be
  combined with `--auto`; in the default mode `Bash` ran without asking.)

## Events observed

`SessionStart` (`source: "startup"`, `client_type: "kimi_code_cli"`,
`profile: "agent"`), `UserPromptSubmit` (`prompt` is an **array of content
parts**, plus `is_steer`), `TurnStarted` (`prompt` as a string, `turn_id`,
`origin_kind`), `PreToolUse` (denied), `PostToolUseFailure` (for the denied
call: `error: {code: "internal", message: <stderr>, retryable: false}`),
`PreToolUse` (allowed), `PostToolUse` (`tool_output` string), `Stop`.
Registered but not fired: `SessionEnd` (none in `-p` mode), `Notification`,
`PermissionRequest`, `PermissionResult`.

Tool name `Bash`; the call id field is `tool_call_id` (not `tool_use_id`).
There is no `transcript_path`.

## Exit 2 on PreToolUse

- The tool did **not** run.
- The model received the stderr text **verbatim, with no prefix**, as the
  tool result; it quoted the reason and ran the fallback command.
- A `PostToolUseFailure` hook fires for the denied call.

## Hook environment

The hook inherits the agent's environment, including the variable that holds
the provider API key (`KIMI_FIXTURE_API_KEY` here) and `KIMI_CODE_HOME`.
