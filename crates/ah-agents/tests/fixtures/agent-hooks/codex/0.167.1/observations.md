# Codex CLI 0.167.1 — hook capture observations

Recorded 2026-12-04 on a Linux workstation. **Real `codex` binary, scripted
model**: `codex exec` talked to Agent Harbor's scenario mock
(`llm-api-proxy test-server --agent-type codex`, Responses API) through a
`model_providers.mock` entry. Every payload here was produced by the real
Codex binary; only the model's replies were scripted (first a call to run
`echo ah-deny-me`, then `echo hi`; the mock returned both calls in one
response, so Codex ran both `PreToolUse` hooks before any tool).

Why not the real model: the operator's `~/.codex/auth.json` is a ChatGPT login
whose access token expired on 2026-12-01. Codex refreshes such a token
proactively, which consumes the single-use refresh token; doing that from a
copy would have invalidated the operator's own login. No other Codex/OpenAI
credential is available on this host.

## Setup that worked

- Private `CODEX_HOME` in a fresh `mktemp -d`.
- `$CODEX_HOME/hooks.json` (`registration.hooks.json`) plus, in
  `$CODEX_HOME/config.toml` (`registration.config.toml`), `[features] hooks = true`
  and one `[hooks.state."<absolute path of hooks.json>:<event_label>:<group>:<handler>"]`
  table per handler with `trusted_hash`. The hash is Agent Harbor's
  `codex_hook_trust_hash` recipe (`crates/ah-agents/src/agent_compaction/launch.rs`)
  with the default timeout 600 s — except `SessionEnd`, whose default timeout
  is 1 s (`codex-rs/hooks/src/events/session_end.rs`), so its identity hashes
  `"timeout":1`. All seven hashes were accepted.
  Note: the hashes in `registration.config.toml` cover the _original_ command
  paths; after the path placeholders were substituted they no longer match.
- `codex exec --skip-git-repo-check --sandbox danger-full-access --json "<prompt>" </dev/null`
  (without `</dev/null` `codex exec` waits for more input on stdin).

## Trust store (measured)

A first run with the same `hooks.json` but **no** `hooks.state` entries ran
**no hook at all**, printed no warning on stderr, and executed
`echo ah-deny-me`. With the hashes present every hook ran.

## Events observed

`SessionStart` (`source: "startup"`), `UserPromptSubmit`, `PreToolUse` x2,
`PostToolUse` (allowed call only), `Stop`, `SessionEnd` (`reason: "other"`).
Registered but not fired: `PermissionRequest` (sandbox bypassed).

The scripted call was `exec_command` with argument `cmd`; Codex reported it to
the hook as `tool_name: "Bash"`, `tool_input: {"command": ...}`.
`tool_response` in `PostToolUse` is a plain string (`"hi\n"`).

## Exit 2 on PreToolUse

- The tool did **not** run (the JSONL stream shows only `echo hi` executing).
- The model received, as the `function_call_output` of the denied call:
  `Command blocked by PreToolUse hook: <stderr>. Command: echo ah-deny-me`.
- Codex logged `ERROR codex_core::tools::router: error=Command blocked by PreToolUse hook: ...`
  on stderr; the turn continued (exit status 0).

## Hook environment

The hook saw `CODEX_HOME` and also the provider key variable `OPENAI_API_KEY`
(here the mock's dummy). It also saw variables the launch's minimal
environment did not set (`NIX_PATH`, `EDITOR`, ...), which suggests the hook
runs through the user's login shell; that cause is inferred, not verified.
