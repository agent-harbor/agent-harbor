---
title: Shared Agent Configuration — Hooks
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode -->

<!-- cspell:words PreCompress callID toolUseID -->

# Lifecycle hooks

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3. Security-critical ([README § Security](README.md#security)).

A **hook** runs a command when something happens in the agent's session: a
session starts, the user submits a prompt, a tool is about to run or has run,
the agent stops. A hook on a "before" event can block the action. Claude
Code's hook format is the de facto common registration shape (Codex, Qwen,
Grok, ZCode, Muse, MiniMax and Crush accept it, Copilot and Kimi Code accept
its event names, Codex and Cursor copy its decisions), but payloads, event
names and decision spellings differ, even among the agents that accept
Claude's shape ([Shim translation](#shim-translation)).

A user writes a hook **once** against a neutral payload. Agent Harbor
registers, in each agent's native hook configuration, one entry per hook that
runs `ah agent-hook run <hook-id>`; that shim translates the agent's native
input into the neutral payload, runs the user's command, and translates its
answer back.

## Keys

`[[agent-config.hooks]]` is an array of tables, merged by concatenation across
layers (system first). An `id` is unique within one layer; an entry whose `id`
(explicit or default) is that of a lower layer's entry replaces it whole, in its
place in the order, and an entry of only `id` and `enabled` is a toggle that
removes (`false`) or restores (`true`) it. The default `id` is `h-` and the
FNV-1a hash of the entry. Each entry:

| Key                 | Type                                                                                          | Meaning                                                                                                                                                                                                                         |
| ------------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                | string                                                                                        | Stable identifier, unique within a layer (a duplicate is a fault of the layer); a higher layer's entry with the same `id` replaces it. Default: a hash of the entry.                                                            |
| `event`             | neutral event name                                                                            | Required. See below.                                                                                                                                                                                                            |
| `matcher`           | neutral tool name or glob over them                                                           | For tool events only (`pre-tool-use`, `post-tool-use`, `post-tool-use-failure`, `permission-request`): which tools (`edit`, `shell`, `mcp:github:*`). A glob outside `mcp:` must match a neutral tool name. Absent: every tool. |
| `command`           | array of strings (argv) or string (run by the [command execution shell](../Configuration.md)) | Required.                                                                                                                                                                                                                       |
| `timeout-secs`      | integer, default `60`                                                                         | Upper bound on the command's run time; an agent's own cap can lower it ([Timeouts](#timeouts)).                                                                                                                                 |
| `on-failure`        | `allow` \| `block`, default `allow`                                                           | What a crash or timeout of the command means on a blocking event.                                                                                                                                                               |
| `agents`, `enabled` | as for commands                                                                               |                                                                                                                                                                                                                                 |

### Neutral events

`session-start`, `session-end`, `user-prompt-submit`, `pre-tool-use`,
`post-tool-use`, `post-tool-use-failure`, `permission-request`, `stop`,
`subagent-start`, `subagent-stop`, `pre-compact`, `notification`.

### The neutral payload and answer

The command receives on standard input one JSON object:
`{ "event", "agent", "agent_version", "session_id", "cwd", "tool"` (neutral
name, tool events only)`, "tool_native", "input"` (the tool's arguments as the
agent gave them)`, "prompt"` (`user-prompt-submit`, always a string)`, "native" }`
(the agent's own payload, unmodified). It may answer on standard output with
`{ "decision": "allow" | "deny" | "ask", "reason", "additional_context" }`;
exit status 2 means `deny` with standard error as the reason, as in every
surveyed agent with command hooks. OpenCode and Amp hooks are plugin
functions with no exit status; their generated plugin denies by throwing
(OpenCode, measured) or by returning a decision (Amp, not measured). An answer an agent cannot
express (`ask` on Codex's `pre-tool-use`) is translated to the stricter
decision it can (`deny`) and the launch report says so.

## Native registration

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

The cells marked _measured_ were observed against the installed agent binary
at the version named; the payloads, registration files and per-agent notes
are in
[crates/ah-agents/tests/fixtures/agent-hooks/](../../crates/ah-agents/tests/fixtures/agent-hooks/README.md).
Every other cell is taken from the agent's documentation or source, as the
basis column says. A neutral event that a measured run registered but did not
fire is not shown to be unavailable: its facet is `unverified`
([README § Capability facets](README.md#capability-facets-and-the-launch-report)),
never `unsupported`.

| Agent           | Where the shim is registered, and the agent's trust step                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Events not available (reported `unsupported`)                                                                                                                                                            | Basis                                                                                                                                                                                                                                      |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Claude Code     | `hooks` in the session's `--settings` file. No trust step.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | none                                                                                                                                                                                                     | Registration: measured, 2.1.322. Events: docs.                                                                                                                                                                                             |
| Codex CLI       | `$CODEX_HOME/hooks.json` (Claude shape and event names), with `[features] hooks = true` in `$CODEX_HOME/config.toml` (the measured config; the feature is on by default, `codex-rs/features/src/lib.rs:1466-1471`). Trust: per handler, a `[hooks.state."<absolute path of hooks.json>:<event_label>:<group_index>:<handler_index>"]` table with `trusted_hash` in the same `config.toml`; the hash covers the normalized handler, timeout included. Codex skips a handler without a matching hash **silently**: no warning, and the action it would have denied runs. Agent Harbor writes each hash itself. | `notification`, `post-tool-use-failure`                                                                                                                                                                  | Registration and trust: measured, 0.167.1 (`codex exec`). Events: source, `HookEventName` (`codex-rs/protocol/src/protocol.rs:1786`) at `rust-v0.167.1`.                                                                                   |
| Gemini CLI      | A session-private extension `$GEMINI_CLI_HOME/.gemini/extensions/agent-harbor/`: `gemini-extension.json` (`name`, `version`) and `hooks/hooks.json` (`{"hooks": {…}}`, the settings shape). Gemini names: `BeforeAgent` (`user-prompt-submit`), `AfterAgent` (`stop`), `BeforeTool`, `AfterTool`, `PreCompress` (`pre-compact`). No trust step, and **not** by trusting the folder ([Gemini CLI and folder trust](#gemini-cli-and-folder-trust)).                                                                                                                                                            | `permission-request`, `subagent-*`, `post-tool-use-failure`                                                                                                                                              | Payloads and events fired: measured, 0.68.0, with the hooks in `settings.json` in a trusted folder. Extension registration: source at `v0.68.0`, not measured. Events: source, `HookEventName` (`packages/core/src/hooks/types.ts:43-55`). |
| Qwen Code       | `hooks` in the session's `.qwen/settings.json` (Claude names)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | none                                                                                                                                                                                                     | docs                                                                                                                                                                                                                                       |
| Copilot CLI     | `$COPILOT_HOME/hooks/agent-harbor.json` (`version: 1`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | none                                                                                                                                                                                                     | docs                                                                                                                                                                                                                                       |
| Cursor CLI      | `hooks.json` in the session's `~/.cursor/`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `permission-request`                                                                                                                                                                                     | docs                                                                                                                                                                                                                                       |
| OpenCode        | A generated plugin `$XDG_CONFIG_HOME/opencode/plugins/<name>.ts` of the session; no entry in `opencode.json`, no trust step. `session-start` is the `event` `session.created`, `user-prompt-submit` is `chat.message`, `pre-tool-use` is `tool.execute.before`, `post-tool-use` is `tool.execute.after`, `stop` is the `event` `session.idle`. The first launch with a plugin installs `@opencode-ai/plugin` into that config directory.                                                                                                                                                                     | none known; every other neutral event is `unverified` (`permission.ask` was registered and did not fire)                                                                                                 | Measured, 1.19.5.                                                                                                                                                                                                                          |
| Amp             | A generated TypeScript plugin `$XDG_CONFIG_HOME/amp/plugins/<name>.ts` of the session: `session.start`, `tool.call`, `tool.result`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`                                                                                                                                         | Registration and those three events: measured, 0.0.1794369644. `unverified`: the deny, and `stop` (`agent.end`, registered, did not fire). Events: docs.                                                                                   |
| Goose           | an Open Plugins `hooks/hooks.json` in the session's `~/.agents/plugins/`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `permission-request`, `subagent-*`, `pre-compact`, `notification`                                                                                                                                        | docs                                                                                                                                                                                                                                       |
| Grok Build      | `$GROK_HOME/hooks/agent-harbor.json` (Claude shape). No trust step.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | none known                                                                                                                                                                                               | Registration: measured, 1.0.77. Events: docs.                                                                                                                                                                                              |
| Antigravity CLI | `config/hooks.json` in the session's `~/.gemini/` (camelCase decisions)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`                                                                                                                                         | docs                                                                                                                                                                                                                                       |
| ZCode           | `hooks.events` in the session's `~/.zcode/cli/config.json`, trusted with `zcode hooks trust grant`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `subagent-*`, `pre-compact`, `notification`, `session-end`                                                                                                                                               | docs                                                                                                                                                                                                                                       |
| Kimi Code       | `[[hooks]]` tables (`event`, `matcher` as a regex, `command`, `timeout`) in `$KIMI_CODE_HOME/config.toml` of the session, Claude event names. No trust step.                                                                                                                                                                                                                                                                                                                                                                                                                                                 | none known; every neutral event but `session-start`, `user-prompt-submit`, `pre-tool-use`, `post-tool-use`, `post-tool-use-failure` and `stop` is `unverified` (`session-end` did not fire in `kimi -p`) | Measured, 2.5.3.                                                                                                                                                                                                                           |
| Muse            | `hooks` in `$XDG_CONFIG_HOME/muse/settings.json` of the session (Claude shape, Claude PascalCase event names). No approval step. Measured with `--trust-workspace`, which the launcher already passes (`crates/ah-agents/src/muse.rs`); whether these user-scope hooks need it was not tested.                                                                                                                                                                                                                                                                                                               | none known                                                                                                                                                                                               | Registration: measured, 1.4.15 (`muse exec`). Events: the MSP schema's `HookEventName` ([Muse.md § Support for custom hooks](../3rd-Party-Agents/Muse.md#support-for-custom-hooks)).                                                       |
| MiniMax         | `unverified`: hooks in a local plugin (`plugins/<name>/.claude-plugin/plugin.json` and `hooks/hooks.json` under the data directory) did not fire in `mcode exec` 0.7.6, and the tool call they should have denied ran.                                                                                                                                                                                                                                                                                                                                                                                       |                                                                                                                                                                                                          | Measured, 0.7.6.                                                                                                                                                                                                                           |

The shim entries are ordered after Agent Harbor's own hooks
([Stackable-Hooks-Coordination-ABI.md](../Stackable-Hooks-Coordination-ABI.md));
a deny from either is a deny.

### Gemini CLI and folder trust

Serves: SAC-AREQ3, under [README § Security](README.md#security).

Gemini CLI's trusted-folder gate is not scoped to one value, so Agent Harbor
does not use it to deliver a hook. Read in source at `v0.68.0`
(`packages/…` paths below):

- **Settings hooks of every scope need a trusted folder.** The hooks the
  registry reads from settings are the merged `hooks` of the system, user
  and workspace files (`cli/src/config/config.ts:1124`). The registry adds
  them only when `isTrustedFolder()` holds, labelled `project` whatever file
  they came from (`core/src/hooks/hookRegistry.ts:177-187`), and the runner
  refuses a `project` hook in an untrusted folder
  (`core/src/hooks/hookRunner.ts:64-79`). A hook in the session-private
  `$GEMINI_CLI_HOME/.gemini/settings.json` is therefore gated exactly like
  one in the repository.
- **Trusting the folder trusts the repository's settings.**
  `GEMINI_CLI_TRUST_WORKSPACE=true` (and `--skip-trust`, which sets it,
  `cli/src/config/config.ts:527-529`) makes every path trusted for the
  process (`core/src/utils/trust.ts:47-56`). In a trusted folder the
  repository's `.gemini/settings.json` is merged
  (`cli/src/config/settings.ts:270`), hooks and MCP servers included. Its
  hooks run after a one-time warning, which also records them so
  the warning is not repeated (`core/src/hooks/hookRegistry.ts:139-167`);
  there is no consent step.
- **Extension hooks are not gated by folder trust.** User extensions load
  from `<home>/.gemini/extensions/` (`cli/src/config/extension-manager.ts:675`,
  `<home>` is `$GEMINI_CLI_HOME` when set, `core/src/utils/paths.ts:22-28`),
  each extension's `hooks/hooks.json` loads when `hooksConfig.enabled` holds
  (`cli/src/config/extension-manager.ts:941-946`, `1124-1128`; on by
  default), and the registry adds an active extension's hooks with no trust
  check (`core/src/hooks/hookRegistry.ts:189-198`).

So the shim is registered as the session-private extension in the table,
whose entries are only values that passed the consent gate. It runs in an
untrusted folder, and a repository's own `.gemini/settings.json` is not
admitted to deliver it. An extension is inactive when the launch passes
`--extensions`/`-e` without its name
(`cli/src/config/extensions/extensionEnablement.ts:146-163`), so the launcher
does not pass that flag. Agent Harbor's non-interactive Gemini launch sets
`GEMINI_CLI_TRUST_WORKSPACE=true` today (`crates/ah-agents/src/gemini.rs`),
which admits the repository's settings as above; the shim does not depend on
it.

## Shim translation

Serves: SAC-AREQ3.

Accepting Claude Code's registration shape does not make an agent's payload
Claude Code's. The shim's native-to-neutral mapping is therefore defined
**per agent** (and per agent version where they differ), and each mapping is
covered by that agent's recorded fixtures in
[crates/ah-agents/tests/fixtures/agent-hooks/](../../crates/ah-agents/tests/fixtures/agent-hooks/README.md).
The differences measured there:

- **Tool names** are native and are mapped to neutral names: the shell tool is
  `Bash` on Claude Code, Kimi Code and Codex (which reports its `exec_command`
  as `Bash`), `run_terminal_command` on Grok, `bash` on Muse and OpenCode,
  `run_shell_command` on Gemini CLI.
- **Field spellings**: Grok sends its own camelCase fields (`hookEventName`
  with snake_case values such as `pre_tool_use`, `toolName`, `toolInput`, …)
  together with Claude's snake_case aliases.
- **Tool results**: `tool_response` is an object on Claude Code, a plain
  string on Codex, and a JSON document serialized into a string on Muse;
  Kimi Code sends `tool_output`, and Gemini CLI wraps its output in
  `tool_response.llmContent`.
- **Call ids**: `tool_use_id` on Claude Code, Codex, Grok and Muse,
  `tool_call_id` on Kimi Code, `callID` on OpenCode and `toolUseID` on Amp.
  Gemini CLI's `BeforeTool` and `AfterTool` carry no call id, so its pre- and
  post-tool events cannot be correlated from the payload.
- **Prompts**: Kimi Code's `UserPromptSubmit` sends `prompt` as an array of
  content parts (`[{"type": "text", "text": …}]`); the shim joins the `text`
  of its `text` parts, in order, into the neutral string, and the whole
  array stays in `native`.
- **Event multiplicity**: Grok fires `Stop` twice in one `-p` session: with
  `reason: "end_turn"` when the turn ends, and again with
  `reason: "shutdown"` after `SessionEnd`, carrying no
  `last_assistant_message`. The shim maps a `Stop` to `stop` unless its
  `reason` is `shutdown`, so the session's end, already reported as
  `session-end`, does not run a `stop` hook a second time. Other `reason`
  values were not observed. Kimi Code fires `PostToolUseFailure` for a call a
  hook denied; Claude Code 2.1.322 does not.

## Timeouts

Serves: SAC-AREQ3.

Some agents cap a hook's timeout below what `timeout-secs` asks for. Codex
CLI caps `SessionEnd` at 3 seconds (`SESSION_END_MAX_TIMEOUT_SEC` in
`codex-rs/hooks/src/events/session_end.rs:23`, source at `rust-v0.167.1`;
values above it are clamped, with a warning,
`codex-rs/hooks/src/engine/discovery.rs:953-966`).

The **effective timeout** of a hook on an agent is the smaller of
`timeout-secs` and the agent's cap for the native event. Agent Harbor writes
the effective timeout into the native entry, so the agent never clamps it
itself, and an agent that hashes the entry for trust (Codex) hashes the value
written. The shim stops the user's command shortly before that limit and
applies `on-failure`, so the shim, not the agent's own timeout handling,
decides the outcome. Where the effective timeout is lower than `timeout-secs`, the
launch report lists the hook as `partial(timeout clamped to <n> s)`.

## Visibility to the model

On a deny, every agent whose deny was measured passes the reason to the
model, wrapped in its own text. Claude Code also shows the model the hook's
full **command line** (`PreToolUse:Bash hook error: [<command line>]: <stderr>`,
measured on 2.1.322). The registered command line, `ah agent-hook run <hook-id>`,
therefore carries nothing but the hook's `id`: no credential, token or
command text is placed in it. The shim reads the rest of the hook from the
entries resolved for the session at launch, after the consent gate
([README § Security](README.md#security)), not from the live configuration,
so an edit made during the session, the agent's own included, cannot change
what a registered hook runs. The `id` itself is visible to the model, so it
is not a place for a secret either.
