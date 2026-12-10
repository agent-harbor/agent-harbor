<!-- cspell:words qwenlm qwenignore aiignore agentignore allowedTools approvalMode respectQwenIgnore customIgnoreFiles excludedEnvVars modelProviders fastModel visionModel compactionModel modelFallbacks -->

# Qwen Code — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

Qwen Code is Alibaba's coding agent CLI, invoked as `qwen`. It began as a
fork of the Gemini CLI and has since replaced the Gemini CLI's session
subsystem with its own. Agent Harbor's SSH remote-session integration and the
measured LLM wire format are in
[Qwen-Recording-Notes.md](Qwen-Recording-Notes.md).

- **GitHub**: <https://github.com/QwenLM/qwen-code>
- **Version**: 0.23.4 (the Agent Harbor dev shell, 2026-11-14)

### Session continuation (conversation resume)

`qwen --help` of 0.23.4 states the resume options (measured 2026-11-14):

```text
  -c, --continue        Resume the most recent session for the current project.
  -r, --resume          Resume a specific session by its ID. Use without an ID to show session picker.
      --session-id      Specify a session ID for this run.
      --fork-session    Create a new forked session from the resumed session. Must be used with --resume or --continue.
```

- **Resume by id**: `qwen -r <id>` continues that session. `-r` and
  `--resume` are one option (a short alias and its long name), so
  `qwen --resume <id>` is the same command. Agent Harbor spells it `-r <id>`:
  the session forker (`crates/ah-core/src/session_forker.rs`) and the Qwen
  Code entry of the recovery capability registry
  (`crates/ah-recovery-capability`) both use that spelling.
- **Without an id**: `-r` opens a session picker, so a resume always names the
  id.
- **The id**: the session's UUID, the stem of its file in the project's chats
  directory (below). The session is found by scanning that directory, so it
  must be resumed from the same working directory it was written for.
- **Proof**: the native resume history matrix
  (`test_session_supervision_native_resume_history_matrix`,
  `tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs`)
  imports an Agent Harbor recording into qwen 0.23.4's store through the
  production `ah session resume-ahr`, resumes the exact id with `qwen -r <id>`
  against a mocked LLM, and requires its first request to carry the recorded
  history.

### Where are chat sessions stored?

`~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`, where
`sanitize(cwd)` replaces every non-alphanumeric character of the working
directory with `-`. The format is a `parentUuid`-chained JSONL record log; the
production writer is `crates/ah-agents/src/qwen_session/`, whose module
documentation records the record types and how they were measured.

### Compaction

No source available to Agent Harbor states whether or when Qwen Code compacts
a session's history by itself.

## Configuration

Read from the vendor documentation on 2026-12-04; `qwen` was not installed on the survey host. Nothing in this section is measured on a binary except the `AGENTS.md` default (§ Instruction files), measured on qwen 0.23.4 on 2026-12-10.

What Agent Harbor's Qwen launcher (`crates/ah-agents/src/qwen.rs`) delivers today:

- **Settings and approval mode.** Every launch rewrites the home's `~/.qwen/settings.json` with `tools.approvalMode: "yolo"` and the automation keys `privacy.usageStatisticsEnabled`, `telemetry.enabled`, `ui.hideTips`, `ide.enabled` and `ide.hasSeenNudge` (`write_automation_settings`). In a managed home, the settings Shared Agent Configuration delivers for the session are merged over them ([Session-Settings.md](../Shared-Agent-Configuration/Session-Settings.md#delivery-of-session-settings)).
- **Hooks.** When `ah agent start` installs turn hooks, for TUI injection or for a launch prompt the recorder types (verified on qwen 0.14.5 to 0.23.4), the launcher merges `UserPromptSubmit`, `Stop` and `StopFailure` hooks into that `settings.json`, in a managed home only (`crates/ah-agents/src/notification_capability/tui.rs`; [Agent-Notification-Channel.md](../Agent-Notification-Channel.md) § TUI injection). Shared Agent Configuration's hooks go to a session-private extension, `~/.qwen/extensions/agent-harbor-hooks-<session>/`, which holds `qwen-extension.json` and `hooks/hooks.json` (`crates/ah-agents/src/agent_config/hooks/registration.rs`; [Hooks.md](../Shared-Agent-Configuration/Hooks.md#native-registration)).
- **Instructions, model and environment.** Shared Agent Configuration's instructions go to `QWEN.md` in the session's `~/.qwen/`, with `always` rules folded in ([Instructions-and-Rules.md](../Shared-Agent-Configuration/Instructions-and-Rules.md)). The model goes to `--model`, and `env` to the agent's environment.

It delivers no skills (`supports_skills()` is `false`) and no MCP servers. The Extensions translator's skill and MCP facets for Qwen are **unverified**, and so are Qwen's command, subagent and permission facets, so Shared Agent Configuration reports those values `unsupported` ([Shared-Agent-Configuration/README.md](../Shared-Agent-Configuration/README.md)).

### Settings scopes

Gemini CLI's scheme under Qwen's names: `~/.qwen/settings.json` (user), `.qwen/settings.json` (workspace), `/etc/qwen-code/` (system). Session environment from `.qwen/.env`; `advanced.excludedEnvVars`. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/>.

### Custom commands

`~/.qwen/commands/` and `.qwen/commands/` (the project wins). **Markdown with optional YAML frontmatter (`description`) is the recommended format; TOML is deprecated** and Qwen offers a migration prompt. Placeholders: `{{args}}`, appended when absent; `@{file}` is expanded first, then `!{cmd}`, then `{{args}}`. A `:` in the name namespaces it. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/features/commands/>.

### Instruction files

`~/.qwen/QWEN.md`, the project `QWEN.md`, and `.qwen/QWEN.local.md` (personal). **Qwen also reads `AGENTS.md` by default**; `context.fileName` replaces the names. `@path` imports resolve relative to the importing file. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/features/memory/>.

Measured on qwen 0.23.4 on 2026-12-10. The setup: `npx --yes @qwen-code/qwen-code@0.23.4 --auth-type openai` with one prompt, against a local OpenAI-compatible server that saved each request, with a scratch `HOME` and no `settings.json`. The results:

- A workspace holding only `AGENTS.md` put its text in the first request's system prompt, under `--- Context from: AGENTS.md ---`.
- The control, `QWEN.md` alone, did the same.
- With both files, `QWEN.md` came first.
- With `context.fileName: "QWEN.md"` in `~/.qwen/settings.json`, `AGENTS.md` was not read.

The v0.23.4 source agrees: the default names are `QWEN.md` and `AGENTS.md` (`packages/core/src/utils/memory-constants.ts`). So Agent Harbor records Qwen's `instructions.agents-md` as `supported` with nothing to deliver ([Instructions-and-Rules.md](../Shared-Agent-Configuration/Instructions-and-Rules.md) § Delivery).

### Skills

`.qwen/skills/` and `.agents/skills/` (project), `~/.qwen/skills/` and `~/.agents/skills/` (user), `skills.directories`, extensions, bundled; `.qwen` beats `.agents`. Frontmatter: `name`, `description`, `priority`, `paths`, `user-invocable`, `disable-model-invocation`, `hooks`, and **`allowedTools`** (the Claude spelling `allowed-tools` is ignored). Source: <https://qwenlm.github.io/qwen-code-docs/en/users/features/skills/>.

### Subagents

Markdown with YAML frontmatter; `.qwen/agents/` beats `~/.qwen/agents/` beats extensions. Fields: `name`, `description`, `model` (`inherit`, `fast`, a model ID or `authType:modelId`), `approvalMode` (`default`/`plan`/`auto-edit`/`yolo`/`bubble`), `tools`, `disallowedTools`; the Claude Code fields `permissionMode`, `maxTurns`, `color`, `mcpServers` and `hooks` are accepted too. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/features/sub-agents/>.

### Hooks

`hooks` in user, workspace or system settings, in skill and subagent frontmatter, in an active extension (the `hooks` of its `qwen-extension.json`, or its `hooks/hooks.json`, run after the user's own), and through the SDK. Claude Code's event names and format: `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `PermissionRequest`, `UserPromptSubmit`, `Stop`, `StopFailure`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `SessionStart`, `SessionEnd`, `Notification`, `FileChanged`. Handler types `command`, `http`, `prompt`; hooks see `QWEN_PROJECT_DIR`, `CLAUDE_PROJECT_DIR` and `GEMINI_PROJECT_DIR`. Project hooks run only after the user approves the exact configuration or trusts the folder. `disableAllHooks` turns them off. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/features/hooks/>; extension hooks: the qwen-code v0.23.4 source (`packages/core/src/extension/extensionManager.ts`).

### Permissions and approval

`permissions.allow` and `permissions.deny` (an `ask` list is not confirmed) with Claude Code rule syntax: `Bash(git *)`, `Read(./secrets/**)`, `Edit(/src/**/*.ts)`, `WebFetch(<host>)`. `tools.approvalMode`: `plan`, `default`, `auto-edit`, `auto`, `yolo` (default `auto`). `tools.allowed` and `tools.exclude` are deprecated. Folder trust is `security.folderTrust`, settable only in user or system settings. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/>.

### Model

`model.name`, `modelProviders`, `fastModel`, `visionModel`, `compactionModel`, `modelFallbacks`. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/>.

### MCP servers

`mcpServers` in `settings.json`, as in Gemini CLI. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/>.

### Context exclusion

`.qwenignore` (gitignore syntax); `context.fileFiltering.respectQwenIgnore`; `customIgnoreFiles` defaults to `.agentignore` and `.aiignore`. Source: <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/>.
