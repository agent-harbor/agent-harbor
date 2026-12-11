# Claude Code 2.1.322 — hook capture observations

<!-- cspell:words HOOKTMP CLAUDECODE denymark -->

Recorded 2026-12-04 on a Linux workstation. Real agent, real model
(`claude -p --model haiku`), one prompt.

## Setup that worked

- Private `CLAUDE_CONFIG_DIR` and `HOME` in a fresh `mktemp -d`; the
  operator's `~/.claude` was not read or written.
- Credential: a `claude setup-token` token from the Agent Harbor account store
  (`~/.config/agent-harbor/credentials/keys/<account>/claude.json`, read only),
  passed as `CLAUDE_CODE_OAUTH_TOKEN`. The operator's `~/.claude/.credentials.json`
  holds no `claudeAiOauth` login, so copying it would not have authenticated.
  The first account tried was refused by the service ("Your organization has
  disabled Claude subscription access for Claude Code"); the second worked.
- Hooks: `--settings <file>` whose `hooks` member is `registration.settings.json`
  (the command path is shown as `/HOOKTMP/cap.sh`). No trust or approval step.
- Flags: `-p --model haiku --allowedTools Bash --output-format stream-json --verbose`.

## Events observed (in order)

`SessionStart` (`source: "startup"`), `UserPromptSubmit`, `PreToolUse` (denied
`echo ah-deny-me`), `PreToolUse` (allowed `echo hi`), `PostToolUse`, `Stop`,
`SessionEnd` (`reason: "other"`).

Registered but not fired in this run: `PostToolUseFailure` (not fired for the
hook-denied call), `PermissionRequest`, `PermissionDenied`, `Notification`.

## Exit 2 on PreToolUse

- The tool did **not** run.
- The model received a `tool_result` with `is_error: true` and content
  `PreToolUse:Bash hook error: [<the hook's full command line>]: <stderr>` —
  the hook's command line (here `/HOOKTMP/cap.sh PreToolUse denymark`) is shown
  to the model together with the stderr reason.
- The model quoted the reason and ran the fallback command; the session
  continued normally (exit status 0).

## Hook environment

`CLAUDE_PROJECT_DIR`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CONFIG_DIR`,
`CLAUDE_EFFORT`, `CLAUDECODE=1`, `CLAUDE_CODE_ENTRYPOINT=sdk-cli`. The
`CLAUDE_CODE_OAUTH_TOKEN` given to the agent was **not** visible to the hook.
