# Native hook payload fixtures

<!-- cspell:words denymark HOOKTMP FHOME FWORKSPACE FHOOKTMP -->

Recorded on 2026-12-04 on a Linux workstation to prepare milestone SAC-M5
("Hooks and the `ah agent-hook run` shim") of
`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`, for
`sac_m5_pre_tool_use_deny_blocks_per_agent` and the shim's native-to-neutral
translation. Each payload was written by the installed agent binary itself
and captured by the hook it ran. Nothing here was hand-written except the
registration files (the configuration we gave the agent; the TOML and
TypeScript ones carry the repository's SPDX licence header, which the agent
never saw) and the `observations.md` notes.

## Layout

```
<agent>/<agent-version>/
  <NativeEvent>.json           first payload the agent sent for that event
  PreToolUse.json              (or BeforeTool.json, tool.execute.before.json, tool.call.json)
                               the call the hook DENIED (`echo ah-deny-me`)
  <pre-tool event>.allowed.json  the next call, which the hook allowed (`echo hi`)
  registration.*               the native hook configuration that worked
  observations.md              setup, events fired, effect of the deny, hook environment
```

Agent directory names follow the sibling fixture trees in
`crates/ah-agents/tests/fixtures/`
(`claude-code`, `codex`, ...).

## How the payloads were captured

Every command-hook agent ran the same capture script, registered once per
event as `<script> <EventName>` (and `<script> PreToolUse denymark` on the
pre-tool event). The script saved stdin byte for byte, its argv and its
environment, then, in `denymark` mode, printed
`AH-FIXTURE-DENY: the capture hook blocks every tool call (label <event>)`
on stderr and **exited 2** when its stdin contained the marker
`ah-deny-me`; otherwise it exited 0. Every run was prompted (or scripted) to
run `echo ah-deny-me` and, if that was blocked, `echo hi`, so one session
yields a denied call, an allowed call and the post-tool payload of the
allowed one. In the registration files the script is the `/HOOKTMP/cap.sh`
path.

OpenCode and Amp have no command hooks. Their fixtures are the arguments
the agent passed to the functions of a capture **plugin**
(`registration.plugin.ts`), serialized to JSON, and the deny is a thrown
error (OpenCode) or a returned decision (Amp). The plugin appended one
compact JSON line per call to a capture log (`{hook, input, output}` for
OpenCode, `{event, payload, ctx}` for Amp). Each fixture is one of those
lines, split out after the run: the hook or event name moved into the file
name, the remaining members were kept (Amp's `payload` is stored under the
key `event`), and the JSON was pretty-printed. No value was changed apart
from the path redactions below. Amp's `ctx` is the context object after a
`JSON.parse(JSON.stringify(...))` round trip, so its functions are absent.
The command-hook fixtures, by contrast, are the hook's standard input byte
for byte apart from the path redactions (Claude Code and Grok end their
payload with a newline; the others do not).

Every agent ran with a private home (and private XDG roots / `*_HOME`
variables) in a fresh `mktemp -d`, a minimal environment (`env -i` with
`HOME`, `USER`, `PATH`, `LANG`, `TERM=dumb`, `TMPDIR`, the D-Bus session
address) and a 150–180 s timeout. The operator's own `~/.claude`, `~/.codex`,
`~/.gemini`, `~/.grok`, `~/.cursor` and `~/.config/*` were never written.

### Real model vs scripted model

| Model                                                      | Agents                             |
| ---------------------------------------------------------- | ---------------------------------- |
| Real model                                                 | Claude Code, Kimi Code, OpenCode   |
| Scripted model: Agent Harbor's `llm-api-proxy test-server` | Codex, Gemini CLI, Grok, Muse, Amp |

For the second group the agent binary is real and produced every payload;
only the model's replies were scripted (`runCmd echo ah-deny-me`, then
`runCmd echo hi`, then a final message). The mock returned both tool calls in
one response, so these agents ran both pre-tool hooks before either tool. The
mock's request log also shows exactly what the agent sent back to the model
for the denied call; that is how "what the model saw" is reported for them.
Each agent's `observations.md` says why its real model could not be used.

## Redactions

Applied by text substitution to every saved file, longest match first, and
then checked with a search for the operator's user name, `/tmp/` and `sk-`:

| Replaced                                                                                            | With                                    |
| --------------------------------------------------------------------------------------------------- | --------------------------------------- |
| the private home inside the run's temp dir                                                          | `/HOME`                                 |
| the run's workspace directory (the agent's cwd)                                                     | `/WORKSPACE`                            |
| the run's temp dir itself (where the capture script lived)                                          | `/HOOKTMP`                              |
| the operator's real home directory, wherever it occurred                                            | `/HOME`                                 |
| the dash-encoded forms of these paths (Claude's `projects/` dir)                                    | `-HOME`, `-WORKSPACE`, `-HOOKTMP`       |
| the percent-encoded forms (Grok's `transcriptPath`)                                                 | `%2FHOME`, `%2FWORKSPACE`, `%2FHOOKTMP` |
| the recording host's name (in the README and `observations.md` notes only; no payload contained it) | "a Linux workstation"                   |

No secret occurs in any payload or registration file. The hook environments
(not saved here) did hold secrets for some agents: see "Hook environment" in
each `observations.md`. The Kimi registration names the environment
variable that held the key, not the key. Codex's `registration.config.toml`
`trusted_hash` values were computed over the original command paths, so they
no longer match the placeholder paths. Session ids, call ids and timestamps
are left as recorded.

## Per-agent results

| Agent (version)                      | Result                                                | Hook config location that worked                                                                                                                              | Native events observed                                                                                                                  | Pre-tool payload fields                                                                                                                                                                                                                                                                                                                                       | Exit 2 / deny on pre-tool                                                                                                               | Hook trust store and how it was satisfied                                                                                                                       |
| ------------------------------------ | ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code 2.1.322                  | measured, real model                                  | `hooks` in a `--settings <file>` (private `CLAUDE_CONFIG_DIR`)                                                                                                | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SessionEnd`                                                   | `session_id`, `transcript_path`, `cwd`, `prompt_id`, `permission_mode`, `effort`, `hook_event_name`, `tool_name` (`Bash`), `tool_input`, `tool_use_id`                                                                                                                                                                                                        | tool not run; model got `is_error` tool_result `PreToolUse:Bash hook error: [<hook command line>]: <stderr>`                            | none                                                                                                                                                            |
| Codex CLI 0.167.1                    | measured, scripted model                              | `$CODEX_HOME/hooks.json` + `[features] hooks = true` + `[hooks.state."<abs hooks.json>:<label>:<group>:<handler>"] trusted_hash` in `$CODEX_HOME/config.toml` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SessionEnd`                                                   | `session_id`, `turn_id`, `transcript_path`, `cwd`, `hook_event_name`, `model`, `permission_mode`, `tool_name` (`Bash` for `exec_command`), `tool_input.command`, `tool_use_id`                                                                                                                                                                                | tool not run; model got `Command blocked by PreToolUse hook: <stderr>. Command: <cmd>`                                                  | yes: per-handler hash. Untrusted hooks were **silently skipped** (no warning, denied command ran). Satisfied by writing the hashes in the private `config.toml` |
| Gemini CLI 0.68.0                    | measured, scripted model                              | `hooks` in `$GEMINI_CLI_HOME/.gemini/settings.json`                                                                                                           | `SessionStart`, `BeforeAgent`, `PreCompress`, `BeforeToolSelection`, `BeforeTool`, `AfterTool`, `AfterAgent`, `SessionEnd`              | `session_id`, `transcript_path`, `cwd`, `hook_event_name`, `timestamp`, `tool_name` (`run_shell_command`), `tool_input` (no call id)                                                                                                                                                                                                                          | tool not run; `policy_violation`; model got `{"error": "Tool execution blocked: <stderr>"}`                                             | folder trust: `GEMINI_CLI_TRUST_WORKSPACE=true`; untrusted case not tested                                                                                      |
| Grok Build 1.0.77                    | measured, scripted model                              | `$GROK_HOME/hooks/agent-harbor.json` (Claude shape)                                                                                                           | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` (twice), `SessionEnd`                                           | camelCase (`hookEventName`=`pre_tool_use`, `sessionId`, `toolName`=`run_terminal_command`, `toolInput`, `toolUseId`, `transcriptPath`, `cwd`, `workspaceRoot`, `permissionMode`, `timestamp`, `toolInputTruncated`) **plus** Claude aliases (`hook_event_name`, `session_id`, `tool_name`, `tool_input`, `tool_use_id`, `transcript_path`, `permission_mode`) | tool not run; model got `Hook denied: <stderr>`                                                                                         | none needed for the user hooks dir                                                                                                                              |
| Muse Code 1.4.15                     | measured, scripted model                              | `hooks` in `$XDG_CONFIG_HOME/muse/settings.json`, Claude PascalCase names                                                                                     | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SessionEnd`                                                   | `cwd`, `hook_event_name`, `model`, `model_provider`, `permission_mode`, `session_id`, `tool_name` (`bash`), `tool_input` (`command`, `description`, `workdir`), `tool_use_id`, `transcript_path` (null), `turn_id`                                                                                                                                            | tool not run; model got `tool blocked by hook: <stderr>`                                                                                | none for settings hooks (workspace trusted with `--trust-workspace`)                                                                                            |
| Kimi Code 2.5.3                      | measured, real model                                  | `[[hooks]]` (`event`, `matcher`, `command`, `timeout`) in `$KIMI_CODE_HOME/config.toml`                                                                       | `SessionStart`, `UserPromptSubmit`, `TurnStarted`, `PreToolUse`, `PostToolUseFailure`, `PostToolUse`, `Stop`                            | `hook_event_name`, `session_id`, `cwd`, `client_type`, `tool_name` (`Bash`), `tool_input`, `tool_call_id`                                                                                                                                                                                                                                                     | tool not run; model got the stderr verbatim; `PostToolUseFailure` fired for the denied call                                             | none                                                                                                                                                            |
| OpenCode 1.19.5                      | measured, real model (free `opencode/big-pickle`)     | plugin `$XDG_CONFIG_HOME/opencode/plugins/<name>.ts`                                                                                                          | plugin hooks `chat.message`, `tool.execute.before`, `shell.env`, `tool.execute.after`, `event` (`session.created`, `session.idle`, ...) | `input: {tool, sessionID, callID}`, `output: {args}`                                                                                                                                                                                                                                                                                                          | no exit status; a **throw** in `tool.execute.before` blocked the tool; tool part `status: "error"`, `error` = the message; model saw it | none                                                                                                                                                            |
| Amp 0.0.1794369644                   | **partial**: payloads recorded, deny **not** measured | plugin `$XDG_CONFIG_HOME/amp/plugins/<name>.ts`                                                                                                               | plugin events `session.start`, `tool.call`, `tool.result`                                                                               | `{thread: {id}, toolUseID, tool, input}` + `ctx`                                                                                                                                                                                                                                                                                                              | not measured: the mock named a tool (`Bash`) this Amp lacks                                                                             | none observed (`PLUGINS=all` was set; necessity untested)                                                                                                       |
| MiniMax Code (`mcode`) 0.7.6         | **not measured**                                      | tried `<MINIMAX_DATA_DIR>/plugins/<name>/{.claude-plugin/plugin.json,hooks/hooks.json}`                                                                       | none fired                                                                                                                              | —                                                                                                                                                                                                                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                               |
| Cursor CLI 2026.11.10                | **not measured**                                      | —                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                                                                                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                               |
| Antigravity CLI (`agy`) 1.5.5        | **measured 2026-12-06, no hook ran**, scripted model  | plugin `$HOME/.gemini/config/plugins/<name>/{plugin.json,hooks.json}` (loaded: "loaded 1 named hooks from 1 hooks.json file(s)")                              | none fired under `agy -p`                                                                                                               | — (no payload)                                                                                                                                                                                                                                                                                                                                                | not blocked: with `--dangerously-skip-permissions` the denied command ran                                                               | none observed; agy recorded the plugin as enabled in `config/config.json`                                                                                       |
| ZCode                                | **not measured**                                      | —                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                                                                                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                               |
| Qwen Code, Copilot CLI, Goose, Crush | **not measured**                                      | —                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                                                                                                                                                                                                                             | —                                                                                                                                       | —                                                                                                                                                               |

Why the last rows have no measurement:

- **MiniMax Code 0.7.6**: no hook fired. Against the scripted model, a local
  plugin laid out as `crates/ah-agents/src/minimax_code.rs` writes it
  (`plugins/<name>/.claude-plugin/plugin.json` + `hooks/hooks.json`, events
  `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, ...)
  ran **no** hook in `mcode exec`, while both scripted `bash` calls executed —
  including `echo ah-deny-me`. A retry with the capture script moved from
  `/tmp` to `~/.cache` (in case `/tmp` was private to the tool sandbox) also
  captured nothing, but that run aborted before any tool call (below), so it
  is inconclusive.
  This contradicts `specs/3rd-Party-Agents/MiniMax-Code.md` § "Measured
  behaviour" (2026-11-25: plugin hooks run in `exec`); the cause was not
  found. Also seen: `mcode exec --timeout 100s` adds an "Execution time
  remaining" reminder after which the mock served an empty turn
  (`EMPTY_RESPONSE`); `mcode plugin list` printed no list and aborted with a
  native assertion in `better-sqlite3` (core dumped), and so did the retry
  `exec` above.
- **Cursor CLI**: cannot authenticate: `cursor-agent status` reports
  "Not logged in" and there is no Cursor credential on this host.
- **Antigravity CLI**: cannot authenticate: no credential under `~/.gemini`;
  a private-home probe asked for a Google OAuth login (timed out after 60 s).
  Measured on 2026-12-06 (SAC-M5) against the scripted model instead, with
  the synthetic login and the `raw-tls-mitm` route of Agent Harbor's agy
  tests: the plugin's `hooks.json` (and the user-level `config/hooks.json`)
  is loaded, but no handler of any event ran in six `agy -p` runs, so there
  are no payload files; `antigravity/1.5.5/observations.md` has the runs.
- **ZCode**: not run, on instruction (it may open a GUI).
- **Qwen Code, Copilot CLI, Goose, Crush**: not installed on this host.

No real-model run was possible for Codex (copying its expired ChatGPT login
would have rotated the operator's refresh token), Gemini, Grok, Amp
(operator not logged in) or Muse (Agent Harbor never reads the operator's
Muse login); see each `observations.md`.

## Where the measurement disagrees with `specs/Shared-Agent-Configuration/Hooks.md`

The spec was not edited. Each item names the spec text and what was seen.

1. **"exit status 2 means `deny` with standard error as the reason, as in
   every surveyed agent"** (§ The neutral payload and answer). True for every
   command-hook agent measured, but the reason reaches the model wrapped
   differently by each agent, and Claude Code also shows the model the hook's
   **full command line**:
   - Claude Code: `PreToolUse:Bash hook error: [<command line>]: <stderr>`
     (so `ah agent-hook run <hook-id>` will be visible to the model);
   - Codex: `Command blocked by PreToolUse hook: <stderr>. Command: <cmd>`;
   - Gemini CLI: `Tool execution blocked: <stderr>` (as `{"error": ...}`);
   - Grok: `Hook denied: <stderr>`;
   - Muse: `tool blocked by hook: <stderr>`;
   - Kimi Code: `<stderr>` with no prefix.
     OpenCode and Amp have no exit status at all (plugin functions; OpenCode
     denies by throwing).
2. **Claude-shaped agents are not Claude-shaped payloads** (intro: "Qwen,
   Grok, ZCode, Muse, MiniMax and Crush accept it"). They accept Claude's
   _registration_ shape, but the payloads differ, so the shim needs a
   per-agent input translation even for them:
   - Grok sends camelCase native fields **and** Claude snake_case aliases,
     `hookEventName` values in snake_case (`pre_tool_use`), and its native
     tool name `run_terminal_command`, not `Bash`;
   - Muse uses tool name `bash` (lowercase), sends `transcript_path: null`
     and `tool_response` as a JSON document serialized into a string;
   - Codex reports its `exec_command` call as `tool_name: "Bash"` with
     `tool_input.command` (Claude-compatible), but `tool_response` is a plain
     string, not Claude's object.
3. **Table row "Codex CLI ... `hooks.json` in `$CODEX_HOME`, entry pre-trusted
   by hash"** is right but incomplete: the trust record lives in
   `$CODEX_HOME/config.toml` as `[hooks.state."<absolute path of
hooks.json>:<event_label>:<group_index>:<handler_index>"] trusted_hash`,
   the hash covers the normalized handler including its **timeout**, and
   `SessionEnd`'s default timeout is 1 s (not 600 s), so its hash differs.
   An untrusted hook is skipped **silently** in `codex exec` (no warning, the
   denied command ran). `[features] hooks = true` was set in the measured
   config; whether Codex 0.167.1 needs it was not tested.
4. **`timeout-secs` default `60`** (§ Keys) cannot hold for Codex
   `SessionEnd`, which Codex clamps to at most 3 s
   (`SESSION_END_MAX_TIMEOUT_SEC` in `codex-rs/hooks/src/events/session_end.rs`
   at tag `rust-v0.167.1`, read in source; not exercised).
5. **Kimi Code has no row in the table.** It has a native command-hook
   system: `[[hooks]]` with `event`, `matcher` (regex), `command`, `timeout`
   in `$KIMI_CODE_HOME/config.toml`, Claude-like event names (plus
   `TurnStarted`, `PermissionResult`, `UserPromptQueued`, `SessionHeartbeat`,
   ... in its schema), exit 2 denies, no trust store. Payload differences:
   `tool_call_id` instead of `tool_use_id`, `user-prompt-submit`'s `prompt` is
   an array of content parts, no `transcript_path`, and `SessionEnd` did not
   fire in `kimi -p`.
6. **Muse, MiniMax: `unverified`.** Muse is now measured: register `hooks` in
   `$XDG_CONFIG_HOME/muse/settings.json` with Claude's PascalCase event names
   (the camelCase `HookEventName` enum listed in
   `specs/3rd-Party-Agents/Muse.md` § Support for custom hooks was not
   needed); events `SessionStart`,
   `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SessionEnd` fired.
   MiniMax remains unverified (see above).
7. **OpenCode: "measured in the milestone".** Measured: available
   `session-start` ≈ `event` `session.created`, `user-prompt-submit` ≈
   `chat.message`, `pre-tool-use` = `tool.execute.before`, `post-tool-use` =
   `tool.execute.after`, `stop` ≈ `event` `session.idle`. `permission.ask` was
   registered but did not fire in a run with no permission prompt. No
   `session-end`, `pre-compact`, `notification` or failure-specific hook was
   observed. The first launch with a plugin installs `@opencode-ai/plugin`
   into the config directory (about two minutes here, and that first run then
   stalled until its timeout), which the shim's launch should account for.
8. **Gemini CLI unsupported list** (`permission-request`, `subagent-*`,
   `post-tool-use-failure`) agrees with Gemini CLI's `HookEventName` enum in
   source (`packages/core/src/hooks/types.ts`), which has no such events; the
   run did not exercise them. But the neutral
   `user-prompt-submit` and `stop` map to Gemini's `BeforeAgent` and
   `AfterAgent`, and `BeforeTool`/`AfterTool` payloads carry **no call id**,
   so a neutral payload cannot correlate a pre- and post-tool event for
   Gemini from the payload alone. Settings hooks also need a trusted folder
   (`GEMINI_CLI_TRUST_WORKSPACE=true` was used);
   `specs/Shared-Agent-Configuration/README.md` § Security mentions only
   Gemini's project-hook fingerprints.
9. **Amp: "all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`"
   are unsupported.** `session.start`, `tool.call`, `tool.result` fired.
   `agent.end` (the `stop` candidate) and `agent.start` did not fire in an
   `--execute` run. The deny was not measured.
10. **Grok "none known" unavailable**: no event was missing, but `Stop` fired
    **twice** in one `-p` session (`reason: "end_turn"`, then
    `reason: "shutdown"` after `SessionEnd`); a neutral `stop` hook would run
    twice.

## Unverified or uncertain

- Events that were registered but did not fire in these short sessions
  (`Notification`, `PermissionRequest`, `PostToolUseFailure` for most agents)
  are **not** shown to be unsupported; the runs did not exercise them.
- With the scripted model both tool calls arrived in one response; with a
  real model they came one per turn. Whether a real model's turn changes any
  payload field for Codex, Gemini, Grok, Muse or Amp was not checked.
- Codex's `PermissionRequest` and `ask` decisions, and every agent's JSON
  stdout answers (`decision`, `hookSpecificOutput`, ...), were not exercised:
  only exit 2 was.
