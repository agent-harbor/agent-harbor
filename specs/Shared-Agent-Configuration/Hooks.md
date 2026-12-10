---
title: Shared Agent Configuration — Hooks
status: proposed
last_updated: 2026-12-05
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
removes (`false`) or restores (`true`) it. From a repository or workspace
layer, switching off a hook the trusted layers leave in effect, by a toggle or
by a definition with `enabled = false`, needs consent, as restoring one a lower
layer disabled does ([README § Security](README.md#security)). The default `id`
is `h-` and the FNV-1a hash of the entry. Each entry:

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
(OpenCode, measured) or by returning a decision (Amp, not measured). Where an
agent documents a JSON deny, the shim writes it too: Cursor CLI's
`{"permission": "deny", "user_message", "agent_message"}` and Copilot CLI's
`{"permissionDecision": "deny", "permissionDecisionReason"}` on standard
output beside exit status 2, and Antigravity CLI's
`{"decision": "deny", "reason"}` with exit status 0 (its hooks answer in
JSON only; the shim's `allow` there is `{}`, never `"allow"`, which would
approve the call outright). An answer an agent cannot
express (`ask` on Codex's `pre-tool-use`) is translated to the stricter
decision it can (`deny`) and the launch report says so.

`tool`, `tool_native` and `input` are present on the four tool events only,
and `prompt` on `user-prompt-submit` only. `tool` is `null` for a native tool
the agent's mapping does not name; such a call runs only the hooks without a
`matcher`. A command string runs with the command execution shell the launch
resolved; an argv array runs as given.

The **blocking events** are `pre-tool-use`, `permission-request` and
`user-prompt-submit`: a `deny` blocks the call, the permission or the prompt,
and `on-failure` applies to a crash or timeout. On every other event the
answer blocks nothing: a `deny` or `ask` there is ignored, and a failure lets
the session proceed.

What the shim passes back is limited to what was measured. The only answer
measured on any agent is the deny of a pre-tool call, so until an agent's
`ask` is measured (its facet's `ask` feature) the shim applies `ask` as
`deny` on every agent, and the launch report lists each hook on a blocking
event as `partial` for it. `additional_context` is not passed to any agent
until its facet's `additional-context` feature is measured. A hook whose
snapshot the shim cannot trust ([Visibility to the model](#visibility-to-the-model))
is answered with a `deny`, so a registered `pre-tool-use` hook is never
skipped silently, unless the agent's own payload names a non-blocking native
event: there the session proceeds, because exit status 2 is not ignored by
the agent (Claude Code and Codex CLI read it on `Stop` as "do not stop").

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

| Agent           | Where the shim is registered, and the agent's trust step                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Events not available (reported `unsupported`)                                                                                                                                                            | Basis                                                                                                                                                                                                                                                                                                                                                  |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Claude Code     | `hooks` in the session's `--settings` file. No trust step.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | none                                                                                                                                                                                                     | Registration: measured, 2.1.322. Events: docs.                                                                                                                                                                                                                                                                                                         |
| Codex CLI       | The launch's one `-c hooks={…}` override (Codex's session-flags configuration layer), after Agent Harbor's own entries, each entry with its `timeout`. Trust: per handler, a `hooks.state."/<session-flags>/config.toml:<event_label>:<group_index>:<handler_index>"` table with `trusted_hash` in the same override; the hash covers the normalized handler, timeout included. Codex skips a handler without a matching hash **silently**: no warning, and the action it would have denied runs. Agent Harbor writes each hash itself. (`$CODEX_HOME/hooks.json` with the same trust in `$CODEX_HOME/config.toml` also works; it is not used because a managed `CODEX_HOME` is shared by the agent's sessions.)                                                                                               | `notification`, `post-tool-use-failure`                                                                                                                                                                  | Registration and trust: measured, 0.167.1 (`codex exec`): `hooks.json` in the fixtures, and the session-flags override with `timeout = 7` by the SAC-M5 probe (2026-12-05). Events: source, `HookEventName` (`codex-rs/protocol/src/protocol.rs:1786`) at `rust-v0.167.1`.                                                                             |
| Gemini CLI      | A session-private extension `$GEMINI_CLI_HOME/.gemini/extensions/agent-harbor-hooks-<session>/`: `gemini-extension.json` (`name`, `version`) and `hooks/hooks.json` (`{"hooks": {…}}`, the settings shape, `timeout` in milliseconds). Gemini names: `BeforeAgent` (`user-prompt-submit`), `AfterAgent` (`stop`), `BeforeTool`, `AfterTool`, `PreCompress` (`pre-compact`). No trust step, and **not** by trusting the folder ([Gemini CLI and folder trust](#gemini-cli-and-folder-trust)).                                                                                                                                                                                                                                                                                                                   | `permission-request`, `subagent-*`, `post-tool-use-failure`                                                                                                                                              | Payloads and events fired: measured, 0.68.0, with the hooks in `settings.json` in a trusted folder. Extension registration: measured, 0.68.0, by the SAC-M5 probe (2026-12-05: `SessionStart` and `BeforeAgent` ran from such an extension, with the agent's environment). Events: source, `HookEventName` (`packages/core/src/hooks/types.ts:43-55`). |
| Qwen Code       | A session-private extension `$HOME/.qwen/extensions/agent-harbor-hooks-<session>/`: `qwen-extension.json` (`name`, `version`) and `hooks/hooks.json` (Claude names and shape, `timeout` in seconds, no `name`, which Qwen uses to collapse hooks). No trust step: Qwen runs an active extension's hooks after the user's own. Not the session's `.qwen/settings.json`: in a managed home that is one document Agent Harbor's own turn hooks are merged into, which delivery never edits; and Qwen does not read hooks from the `QWEN_CODE_SYSTEM_SETTINGS_PATH` file (only user and trusted project settings).                                                                                                                                                                                                 | none                                                                                                                                                                                                     | Events: docs. Extension hooks: source, qwen-code 0.23.4 (`HookRegistry.processHooksFromConfig`, the extension loader's `hooks/hooks.json`).                                                                                                                                                                                                            |
| Copilot CLI     | `$COPILOT_HOME/hooks/agent-harbor-hooks-<session>.json`: `version: 1`, each handler `{"type": "command", "bash", "timeoutSec"}` under the camelCase event (`userPromptSubmitted`, `agentStop`, …). No trust step.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | none                                                                                                                                                                                                     | docs                                                                                                                                                                                                                                                                                                                                                   |
| Cursor CLI      | An untracked `.cursor/hooks.json` in the workspace (delivery rule 3): `version: 1`, each handler `{"type": "command", "command", "timeout"}` (seconds) under Cursor's event (`beforeSubmitPrompt`, `preToolUse`, `stop`, …). cursor-agent loads project hooks with no trust step. Not `~/.cursor/hooks.json`: in a managed home that is one document Agent Harbor's own turn hooks are merged into, which delivery never edits. A second session in the same workspace finds the file present (`location-occupied`).                                                                                                                                                                                                                                                                                           | `permission-request`, `notification`                                                                                                                                                                     | Events: docs. Locations: source, cursor-agent 2026.11.10-731fb78 (user, project and Claude Code settings paths; project hooks loaded by default).                                                                                                                                                                                                      |
| OpenCode        | A generated plugin `$XDG_CONFIG_HOME/opencode/plugins/agent-harbor-hooks-<session>.ts` of the session; no entry in `opencode.json`, no trust step. `session-start` is the `event` `session.created`, `user-prompt-submit` is `chat.message`, `pre-tool-use` is `tool.execute.before`, `post-tool-use` is `tool.execute.after`, `stop` is the `event` `session.idle`. The plugin runs the shim with `{"hook", "input", "output"}` and throws the reason of exit status 2. The first launch with a plugin installs `@opencode-ai/plugin` into that config directory.                                                                                                                                                                                                                                             | none known; every other neutral event is `unverified` (`permission.ask` was registered and did not fire)                                                                                                 | Measured, 1.19.5.                                                                                                                                                                                                                                                                                                                                      |
| Amp             | A generated TypeScript plugin `$XDG_CONFIG_HOME/amp/plugins/agent-harbor-hooks-<session>.ts` of the session: `session.start`, `tool.call`, `tool.result`. The plugin runs the shim with `{"name", "event"}` and returns `{action: "reject", message}` on exit status 2. Not registered while the deny is unverified.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`                                                                                                                                         | Registration and those three events: measured, 0.0.1794369644. `unverified`: the deny, and `stop` (`agent.end`, registered, did not fire). Events: docs.                                                                                                                                                                                               |
| Goose           | A session-private Open Plugins plugin `$HOME/.agents/plugins/agent-harbor-hooks-<session>/hooks/hooks.json` (Claude names and shape, `timeout` in seconds, no `matcher`: Goose skips a rule whose matcher is a bare `*`). No manifest and no trust step. Goose records a discovered plugin as enabled in its `config.yaml`; that entry outlives the session.                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `permission-request`, `subagent-*`, `pre-compact`, `notification`                                                                                                                                        | docs; locations: source (Goose `plugins/discovery.rs`, `config/paths.rs`)                                                                                                                                                                                                                                                                              |
| Grok Build      | `$GROK_HOME/hooks/agent-harbor-hooks-<session>.json` (Claude shape, `timeout` in seconds). No trust step.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | none known                                                                                                                                                                                               | Registration: measured, 1.0.77 (`agent-harbor.json` in the fixtures; a session-named file with `timeout` by the SAC-M5 probe, 2026-12-05, with the agent's environment). Events: docs.                                                                                                                                                                 |
| Antigravity CLI | `unverified`, so not registered. The form is a session-private plugin `~/.gemini/config/plugins/agent-harbor-hooks-<session>/`: `plugin.json` and a `hooks.json` holding one named hook set (`{"<name>": {"enabled": true, "PreToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command", "timeout"}]}], "Stop": [{…}]}}`); answers are JSON, `{"decision": "deny", "reason"}` to deny and `{}` to leave the call to the agent's own permission check (`"allow"` would approve it). Measured on 1.5.5: agy loads the plugin's hooks (and the user-level `config/hooks.json`) but ran no handler of any event under `agy -p`, so a deny would not block; it also records the plugin as enabled in `config/config.json`. Not `config/hooks.json`, which Agent Harbor's own turn hooks are merged into. | all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`                                                                                                                                         | Measured, 1.5.5 (SAC-M5, 2026-12-06: plugin discovered, no handler ran in six `agy -p` runs). Events and answers: docs (agy's embedded "Lifecycle Hooks" document).                                                                                                                                                                                    |
| ZCode           | `no-session-private-location`, so not registered. The user-level `hooks.events` in `~/.zcode/cli/config.json` (with `hooks.enabled: true`; `process` hooks, an argv with `timeoutMs`) has no trust step, but in a managed home it is one document the agent's sessions share and the ZCode launcher rewrites at every launch. The workspace's `.zcode/config.json` hooks run only once `zcode hooks trust grant` has recorded them in ZCode's trust store, which only running ZCode does (Agent Harbor never runs ZCode outside a launch).                                                                                                                                                                                                                                                                     | `subagent-*`, `pre-compact`, `notification`, `session-end`                                                                                                                                               | Source, ZCode 3.17.2 (its bundled `diagnosing-hooks` skill; `zcode.cjs`, the workspace hook trust store `security/workspace-hook-trust-v1.json`). The table's earlier "trusted with `zcode hooks trust grant`" was the workspace's step, not the user file's.                                                                                          |
| Kimi Code       | `[[hooks]]` tables (`event`, `matcher` as a regex, `command`, `timeout`) in `$KIMI_CODE_HOME/config.toml` of the session, Claude event names. No trust step. Agent Harbor has no Kimi Code launcher yet, so nothing is registered; the shim translates its payload.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | none known; every neutral event but `session-start`, `user-prompt-submit`, `pre-tool-use`, `post-tool-use`, `post-tool-use-failure` and `stop` is `unverified` (`session-end` did not fire in `kimi -p`) | Measured, 2.5.3.                                                                                                                                                                                                                                                                                                                                       |
| Muse            | The launch's `-c hooks.<Event>=[…]` overrides (Claude shape, Claude PascalCase event names), one per event, after Agent Harbor's own group for that event. No approval step. The fixtures registered the same entries in `$XDG_CONFIG_HOME/muse/settings.json`; the `-c` form is the one the Muse launcher uses for its own hook (verified with 1.4.8, `crates/ah-agents/src/muse.rs`). Measured with `--trust-workspace`, which the launcher already passes; whether these hooks need it was not tested.                                                                                                                                                                                                                                                                                                      | none known                                                                                                                                                                                               | Registration: measured, 1.4.15 (`muse exec`, `settings.json`). Events: the MSP schema's `HookEventName` ([Muse.md § Support for custom hooks](../3rd-Party-Agents/Muse.md#support-for-custom-hooks)).                                                                                                                                                  |
| MiniMax         | `unverified`: hooks in a local plugin (`plugins/<name>/.claude-plugin/plugin.json` and `hooks/hooks.json` under the data directory) did not fire in `mcode exec` 0.7.6, and the tool call they should have denied ran.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |                                                                                                                                                                                                          | Measured, 0.7.6.                                                                                                                                                                                                                                                                                                                                       |

The shim entries are ordered after Agent Harbor's own hooks
([Stackable-Hooks-Coordination-ABI.md](../Stackable-Hooks-Coordination-ABI.md));
a deny from either is a deny. Each is a separate entry, so a user hook's
answer cannot stop one of Agent Harbor's from running: Claude Code runs the
matching hooks of an event in parallel, and Codex CLI and Muse Code run every
handler of the event. On Claude Code an isolated launch keeps Agent
Harbor's own hooks in the session home's `settings.json` and the shim entries
in `--settings`, which Claude Code merges.

Only the rows the capability facet records as delivering are registered:
Claude Code, Codex CLI, Gemini CLI, Grok Build, Muse Code and OpenCode
(measured), and Qwen Code, Copilot CLI, Cursor CLI and Goose (documented).
Amp and Antigravity CLI are `unverified` (measured: no deny observed, no
hook fired), MiniMax Code is `unverified` (its hooks did not fire), ZCode is
`unsupported` (`no-session-private-location`), and the Cursor and
Antigravity GUI launchers are measured on macOS (SAC-M9); their hooks are
reported with the facet's reason and not registered.

### Session-private registration

Serves: SAC-AREQ3, under [README § Security](README.md#security).

A registration that is a launch argument (Claude Code, Codex CLI, Muse Code)
holds for the agent's process alone. A file registration (Gemini CLI, Qwen
Code, Grok Build, Copilot CLI, Goose, OpenCode, Amp, Antigravity CLI) goes
into the agent's managed home (delivery rule 2), which the agent's other
sessions also read; Cursor CLI's goes into the workspace (rule 3), which any
run of the agent there reads. Its file is named after the
session (`agent-harbor-hooks-<first 8 characters of the session id>`;
Cursor CLI's is the project's `hooks.json`, which another session in the
same workspace then finds present) and removed at teardown, and the launch sets `AH_AGENT_HOOK_SESSION=<session id>`
in the agent's environment. The shim skips such a hook, answering `allow`,
only when that variable names **another** session, so a concurrent session of
the same agent that registered its own hooks runs none of this one's. The
guard fails closed: when the variable is missing the shim runs the hook,
because the registration's command line already names this session's
snapshot and a missing variable is no evidence of another session. An agent
that ran its hooks without its own environment would otherwise have every
such hook answered `allow` unseen. The cost is that a run of the agent that
reads the location without the variable, such as a concurrent session
launched with no hooks of its own, also runs this session's hooks on its own
calls.

Each agent with a file registration passes its own environment to its hook
commands:

- Gemini CLI 0.68.0 and Grok Build 1.0.77: measured. The generated OpenCode
  and Amp plugins pass theirs.
- Qwen Code 0.23.4: source. `executeCommandHook` spawns the hook with
  `env: {...sanitizeChildEnv(process.env), …, ...hookConfig.env}`, and
  `sanitizeChildEnv` deletes only four Qwen-internal secret variables.
- Copilot CLI 1.0.40: source, from the bundled `app.js`. The hook runner
  spawns with an environment that is `process.env` behind a proxy, which
  removes only a fixed deny-list of Copilot job and provider variables and
  adds `COPILOT_CLI`, `CLAUDE_PROJECT_DIR` and `COPILOT_PROJECT_DIR`.
- Goose 1.61.0: source, `crates/goose/src/hooks/mod.rs` `hook_command`. It
  runs `sh -c` with the parent environment plus `PLUGIN_ROOT`. The exception
  is Goose inside Flatpak (`/.flatpak-info` present), where hooks run through
  `flatpak-spawn --host`. That passes only `PATH` and `PLUGIN_ROOT`, so the
  hooks run without the variable, and the fail-closed rule above is what
  keeps them running.
- Cursor CLI 2026.11.10-731fb78: source. The hook runner passes only its
  hook variables to its shell executor, and the bundle's shell executors
  merge them over `{...process.env, …}`. The link from the hook runner to
  those executors is inferred from the options they share, not traced, so
  this row rests on the fail-closed rule too.

A launch on the caller's own home has no
session-private place for a file registration in the agent's home: those hooks are
`unsupported` (`no-session-private-location`), and nothing is written.

The shim applies the neutral `matcher` itself: a native entry has no matcher
(or `"*"` on a tool event, the shape the fixtures registered), and a tool
the matcher does not match is answered `allow` without running the command.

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
written. The shim stops the user's command (and every process it started in its
process group) shortly before that limit, a tenth of it and at most one
second earlier, and applies `on-failure`, so the shim, not the agent's own
timeout handling, decides the outcome. Where the effective timeout is lower than `timeout-secs`, the
launch report lists the hook as `partial(timeout clamped to <n> s)`.

## Visibility to the model

On a deny, every agent whose deny was measured passes the reason to the
model, wrapped in its own text. Claude Code also shows the model the hook's
full **command line** (`PreToolUse:Bash hook error: [<command line>]: <stderr>`,
measured on 2.1.322). The registered command line,
`ah agent-hook run --session <snapshot> --digest <sha256> <hook-id>`, therefore
carries no credential, token or command text: only the hook's `id`, the path
of the session's hook snapshot and the snapshot's SHA-256. `ah` is named by
its absolute path at launch. The shim reads the rest of the hook from the
snapshot, the entries resolved for the session at launch after the consent
gate ([README § Security](README.md#security)), which the launch writes once
into the session's own directory
(`<AH_HOME>/agent-config/sessions/<id>/hooks/session.json`, removed at
teardown); the live configuration is never read. A snapshot whose digest is
not the registered one is refused, so an edit made during the session, the
agent's own included, cannot change what a registered hook runs. The agent
is named in the snapshot, not on the command line. The `id` is visible to
the model, so it is not a place for a secret either.
