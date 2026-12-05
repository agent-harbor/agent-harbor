<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen QWEN Antigravity opencode keymap autopilot seatbelt landlock bwrap jsonc ripgrep toolshim TOOLSHIM pinentry coreutils catwalk CATWALK Bedrock bedrock toolbox toolboxes TOOLBOX mdns mdnsDomain sysadmin kimi KIMI daltonized windsurf unelevated readwrite Readwrite autoaccept -->

# Agent-specific configuration concepts (2026-12-04)

Requested by the operator on 2026-12-04 (SAC-AREQ4): the survey lists, per
agent, the configuration concepts that the shared design does not cover, and
Agent Harbor offers a way to set each one. The design is
[Agent-Specific.md](../../../specs/Shared-Agent-Configuration/Agent-Specific.md).

**Out of scope here** (the shared keys cover them): user commands,
instructions, scoped rules, skills, MCP servers, subagents, hooks, permission
rules and the approval mode, model and effort, session environment, context
exclusion, telemetry, auto-memory, commit attribution, theme, notifications,
status line, and plugins.

**Method.** Three research passes on 2026-12-04, one per group of the
[README](README.md). Each pass read the group report, Agent Harbor's
per-agent spec and launcher, then the vendor's documentation or source,
fetched that day. No agent binary was run. Where a vendor publishes nothing,
the row cites the shipped bundle or Agent Harbor's spec, and says so.

**Status column.**

- **studied**: a user commonly sets it, and its key and type are confirmed.
  The spec gives it a key: a shared key when two or more agents have the
  concept ([below](#concepts-shared-by-two-or-more-agents)), an
  agent-specific key in Agent-Specific.md when only one does, or the Agent
  Harbor key that owns it.
- **pass-through only**: niche, experimental, or unconfirmed. It is set
  through the agent's native pass-through,
  `agent-config.agents.<agent>.native.<native key>`.

Each agent's "Session-private target" line names where Agent Harbor can write
these settings for one session. Delivery to that location is defined in the
spec.

## Concepts shared by two or more agents

By the spec's shared-first rule, a concept in two or more supported agents
gets a shared key. Reading the per-agent tables below across agents gives
these (agents with only a pass-through row for the concept in parentheses):

| Concept                      | Agents                                                                                | Shared key                                 |
| ---------------------------- | ------------------------------------------------------------------------------------- | ------------------------------------------ |
| The agent's own sandbox      | Claude Code, Codex, Gemini, Qwen, Copilot, Cursor, Antigravity, Grok, Muse, (MiniMax) | `agent-sandbox`                            |
| Language servers             | Qwen, Copilot, OpenCode, Crush, Grok                                                  | `lsp`                                      |
| Vim editing                  | Claude Code, Codex, Gemini, Qwen, Copilot, Cursor, Amp, Antigravity, Grok, (Muse)     | `ui.vim-mode`                              |
| Compaction and its threshold | Claude Code, Codex, Gemini, Qwen, OpenCode, Goose, Crush, Grok, Kimi, (Muse)          | `compaction.{auto,threshold}`              |
| Thinking display             | Claude Code, Muse, (Codex, Cursor, Grok, Goose, Kimi)                                 | `ui.show-thinking`                         |
| Disabled tools               | Amp, ZCode, Kimi (and the flags of Claude Code, Copilot, Grok)                        | `disabled-tools`                           |
| Turn limit                   | Goose, Kimi, MiniMax, (Muse), Gemini and Qwen per session                             | `max-turns`                                |
| Session retention            | Claude Code, Qwen, Gemini, (Grok, Muse)                                               | `session-retention-days`                   |
| Additional directories       | Claude Code, Gemini, Qwen, Copilot, Antigravity                                       | `additional-directories`                   |
| Render mode                  | Claude Code, Grok, MiniMax, Kimi, (Antigravity)                                       | `ui.screen`                                |
| Key bindings                 | Codex, OpenCode, Amp, (Antigravity)                                                   | `agents.<agent>.keymap` (agent vocabulary) |
| Checkpointing                | Claude Code, Gemini, Qwen, OpenCode, (Cursor)                                         | `checkpointing`                            |
| External editor              | Gemini, Antigravity, Kimi, (Qwen, Goose)                                              | `ui.editor`                                |
| Secondary model              | Qwen, Kimi, (OpenCode, Crush, MiniMax)                                                | `agents.<agent>.secondary-model`           |
| Subagent switch              | Grok, ZCode, (Crush)                                                                  | `subagent-delegation`                      |
| Web tools                    | Codex, Grok, (Muse, MiniMax)                                                          | `web-search`, `web-fetch`                  |
| Shell                        | Claude Code, OpenCode, Goose                                                          | `shell`                                    |
| Tips                         | Claude Code, (Antigravity, Cursor)                                                    | `ui.tips`                                  |
| Reading other agents' files  | Muse, (Amp, OpenCode)                                                                 | `context.read-other-agents`                |
| Shell timeout                | Grok, Kimi, (Qwen)                                                                    | `shell-timeout-secs`                       |
| Transcript detail            | Antigravity, Muse, (Claude Code)                                                      | `ui.transcript-detail`                     |
| Output style                 | Claude Code, Qwen                                                                     | `output-style`, `output-styles.<name>`     |
| Fallback models              | Claude Code, Qwen                                                                     | `agents.<agent>.fallback-models`           |
| Tool subprocess environment  | Codex, (Grok)                                                                         | `tool-environment`                         |
| Ask-user tool                | Copilot, (MiniMax)                                                                    | `ask-user`                                 |
| Session titles               | Goose, (Kimi)                                                                         | `session-titles`                           |
| Prompt history               | Codex, Antigravity                                                                    | `prompt-history`                           |
| Context-window override      | Codex, (Goose)                                                                        | `context-window`                           |
| Show costs                   | Amp, (Goose)                                                                          | `ui.show-costs`                            |
| Non-interactive time limit   | MiniMax, (Antigravity)                                                                | `headless-timeout`                         |
| Dangerous-command guard      | Kimi, Crush, (Goose)                                                                  | `dangerous-command-guard`                  |

Also shared, and owned by Agent Harbor rather than keyed: folder trust (nine
agents), self-update (eight), provider endpoints and credential stores.
Copilot's URL allow and deny lists are the existing `web-fetch(domain:…)`
permission rules, and Muse's approval judge and permission profiles are the
native forms of the approval mode and the agent sandbox.

## Claude Code

Session-private target: the `--settings <file>` document (JSON, above the user,
project and local files), or `~/.claude/settings.json` in a session home.
`~/.claude.json` keys (global config) are reachable only in a session home.

| Concept                       | Native key / file                                                                                             | What it does                                                 | Type                                         | Status            | Source                                               |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------ | -------------------------------------------- | ----------------- | ---------------------------------------------------- |
| Output style                  | `outputStyle`; style files `output-styles/<name>.md` (`name`, `description`, `keep-coding-instructions`)      | Replaces the role, tone and format part of the system prompt | string; Markdown file                        | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Response language             | `language`                                                                                                    | Language Claude answers in                                   | string                                       | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Bash sandbox                  | `sandbox.{enabled,autoAllowBashIfSandboxed,excludedCommands,allowUnsandboxedCommands}`                        | OS sandbox for Bash on macOS, Linux and WSL2                 | bool, bool, string array, bool               | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Sandbox network and files     | `sandbox.network.{allowedDomains,…}`, `sandbox.filesystem.{allowWrite,denyRead,…}`                            | Hosts and paths sandboxed commands may reach                 | string arrays, bools, ports                  | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Additional directories        | `permissions.additionalDirectories`; `--add-dir`                                                              | File access outside the working directory                    | path array                                   | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Working-directory confinement | `permissions.blockReadsOutsideWorkingDirectories`, `…Writes…`                                                 | File tools refuse paths outside the working directories      | bool                                         | pass-through only | <https://code.claude.com/docs/en/settings>           |
| Checkpointing                 | `fileCheckpointingEnabled`; `/rewind`                                                                         | File snapshots for rewind                                    | bool, default `true`                         | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Fallback models               | `fallbackModel`                                                                                               | Models tried in order when the primary is overloaded         | array of up to 3 model ids                   | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Extended thinking             | `alwaysThinkingEnabled`, `showThinkingSummaries`                                                              | Thinking on or off; full thinking summaries                  | bool, bool                                   | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Auto-compaction               | `autoCompactEnabled`, `autoCompactWindow`                                                                     | Compaction on or off; how full the context gets first        | bool; integer tokens ≥ 100000                | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Transcript retention          | `cleanupPeriodDays`                                                                                           | Days transcripts are kept                                    | number                                       | studied           | <https://code.claude.com/docs/en/settings>           |
| Spinner tips and verbs        | `spinnerTipsEnabled`, `spinnerTipsOverride {tips,tipsFile,label,excludeDefault}`, `spinnerVerbs {verbs,mode}` | Text shown under the spinner                                 | bool; object; object (`append` \| `replace`) | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Input editor mode             | `editorMode`                                                                                                  | Vim bindings in the prompt                                   | `normal` \| `vim`                            | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Renderer                      | `tui`                                                                                                         | Fullscreen or classic renderer                               | `default` \| `fullscreen`                    | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Git worktrees                 | `worktree.{baseRef,symlinkDirectories,sparsePaths,bgIsolation}`                                               | How `--worktree` and background sessions create worktrees    | object                                       | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Plans directory               | `plansDirectory`                                                                                              | Where plan mode writes plans                                 | path                                         | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Shell for `!` commands        | `defaultShell`                                                                                                | Bash or PowerShell                                           | `bash` \| `powershell`                       | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Built-in git instructions     | `includeGitInstructions`                                                                                      | Removes the built-in commit and PR guidance                  | bool, default `true`                         | studied           | <https://code.claude.com/docs/en/settings-reference> |
| Verbose tool output           | `verbose`                                                                                                     | Full tool output                                             | bool                                         | pass-through only | <https://code.claude.com/docs/en/settings-reference> |
| Update channel                | `autoUpdatesChannel`                                                                                          | Release channel                                              | string                                       | pass-through only | <https://code.claude.com/docs/en/settings-reference> |
| Credential helper, login      | `apiKeyHelper`, `forceLoginMethod`                                                                            | Command producing the API credential; login method           | string                                       | pass-through only | <https://code.claude.com/docs/en/settings-reference> |
| Model restrictions            | `availableModels`, `modelOverrides`, `maxEffortLevel`                                                         | Model allow-list, id map, effort cap                         | array; object; effort level                  | pass-through only | <https://code.claude.com/docs/en/settings-reference> |
| Auto-mode classifier          | `autoMode.*`, `useAutoModeDuringPlan`                                                                         | Extra rules for the `auto` permission classifier             | object; bool                                 | pass-through only | <https://code.claude.com/docs/en/settings-reference> |

Findings: Claude Code now checkpoints files (`fileCheckpointingEnabled`,
`/rewind`), which [Claude-Code.md](../../../specs/3rd-Party-Agents/Claude-Code.md)
denies, and the launcher seeds the gate `tengu_use_file_checkpoints: false`
in the session's `~/.claude.json`. `sandbox.autoAllowBashIfSandboxed`
defaults to `false` since 2.1.324.

## Codex CLI

Session-private target: `$CODEX_HOME/config.toml` (TOML; the launcher owns
`CODEX_HOME`), or `-c key=value` per leaf. `--profile <name>` layers
`$CODEX_HOME/<name>.config.toml`; `[profiles.x]` is no longer read
(since 0.134).

| Concept                    | Native key / file                                                                                                      | What it does                                         | Type                                                              | Status            | Source                                                        |
| -------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- | ----------------------------------------------------------------- | ----------------- | ------------------------------------------------------------- |
| Named profiles             | `--profile <name>` → `$CODEX_HOME/<name>.config.toml`                                                                  | An overlay on the base configuration                 | file and flag                                                     | studied           | <https://learn.chatgpt.com/docs/config-file/config-advanced>  |
| Sandbox mode               | `sandbox_mode`; `--sandbox`                                                                                            | OS sandbox for commands                              | `read-only` \| `workspace-write` \| `danger-full-access`          | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Workspace-write sandbox    | `sandbox_workspace_write.{writable_roots,network_access,exclude_tmpdir_env_var,exclude_slash_tmp}`                     | Extra writable roots, network, tmp handling          | path array, bool, bool, bool                                      | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Permission profiles        | `default_permissions`; `[permissions.<name>]` (`extends`, `filesystem`, `network.*`)                                   | The newer sandbox model; not combined with the above | string; table                                                     | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Windows sandbox            | `windows.sandbox`                                                                                                      | Windows sandbox backend                              | `mxc` \| `elevated` \| `unelevated`                               | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Folder trust               | `projects.<path>.trust_level`                                                                                          | Gates the project's `.codex/` layers                 | `trusted` \| `untrusted`                                          | studied           | <https://learn.chatgpt.com/docs/config-file/config-advanced>  |
| Reasoning summary          | `model_reasoning_summary`                                                                                              | Detail of reasoning summaries                        | `auto` \| `concise` \| `detailed` \| `none`                       | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Verbosity                  | `model_verbosity`                                                                                                      | Length of the model's output                         | `low` \| `medium` \| `high`                                       | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Reasoning display          | `hide_agent_reasoning`, `show_raw_agent_reasoning`                                                                     | Hide reasoning, or show it raw                       | bool                                                              | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Web search                 | `web_search`; `tools.web_search`; `--search`                                                                           | Web search mode and scope                            | `disabled` \| `cached` \| `indexed` \| `live`                     | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Shell environment policy   | `shell_environment_policy.{inherit,set,filters,ignore_default_excludes}`                                               | Environment the tool subprocesses get                | table (`inherit`: `all` \| `core` \| `none`)                      | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| History                    | `history.persistence`, `history.max_bytes`                                                                             | Whether `history.jsonl` is kept, and its cap         | `save-all` \| `none`; number                                      | studied           | <https://learn.chatgpt.com/docs/config-file/config-advanced>  |
| File opener                | `file_opener`                                                                                                          | URI scheme for clickable citations                   | `vscode` \| `vscode-insiders` \| `windsurf` \| `cursor` \| `none` | studied           | <https://learn.chatgpt.com/docs/config-file/config-advanced>  |
| TUI keymap and screen      | `tui.keymap.<context>.<action>`, `tui.alternate_screen`, `tui.vim_mode_default`; `tui.animations`, `tui.show_tooltips` | Key bindings, alternate screen, vim mode             | table; `auto` \| `always` \| `never`; bool                        | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Compaction                 | `model_auto_compact_token_limit`, `model_context_window`, `compact_prompt`                                             | When to compact, context size, summary prompt        | number; number; string                                            | studied           | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Project-doc limits         | `project_doc_max_bytes`, `project_root_markers`, `model_instructions_file`                                             | AGENTS.md size cap, root detection, instruction file | number; array; path                                               | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Custom providers           | `model_providers.<id>.*`, `model_provider`                                                                             | Bring-your-own-key and gateway providers             | table                                                             | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Service tier, review model | `service_tier`, `review_model`                                                                                         | Priority tier; the model `/review` uses              | string                                                            | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Auto-review of approvals   | `approvals_reviewer`; `--approve-for-me`                                                                               | An LLM reviewer answers approval prompts             | `user` \| `auto_review`                                           | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Update check               | `check_for_update_on_startup`                                                                                          | Startup update check                                 | bool                                                              | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Credential stores          | `cli_auth_credentials_store`, `mcp_oauth_credentials_store`, `forced_login_method`                                     | Where credentials are kept; forced login method      | enums                                                             | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Feature flags              | `features.<name>`; `--enable` / `--disable`                                                                            | Experimental and stable feature switches             | bool or table                                                     | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |
| Log and state directories  | `log_dir`, `sqlite_home`                                                                                               | Where logs and the state database live               | path                                                              | pass-through only | <https://learn.chatgpt.com/docs/config-file/config-reference> |

Findings: `personality` is deprecated. A trusted project's `.codex/config.toml`
cannot set `model_provider(s)`, `notify`, `profile(s)`, `otel` or the base URLs.

## Gemini CLI

Session-private target: `$GEMINI_CLI_HOME/.gemini/settings.json` (JSON).
`GEMINI_CLI_SYSTEM_SETTINGS_PATH` can point the highest-precedence layer at a
session file. No `--settings` flag.

| Concept                   | Native key / file                                                                                  | What it does                                       | Type                                         | Status            | Source                                               |
| ------------------------- | -------------------------------------------------------------------------------------------------- | -------------------------------------------------- | -------------------------------------------- | ----------------- | ---------------------------------------------------- |
| Checkpointing             | `general.checkpointing.enabled`; `/restore`                                                        | Shadow-git snapshot before file-modifying tools    | bool, default `false`                        | studied           | <https://geminicli.com/docs/reference/configuration> |
| Sandbox                   | `tools.sandbox`, `tools.sandboxAllowedPaths`, `tools.sandboxNetworkAccess`; `GEMINI_SANDBOX`; `-s` | Runs tools in a container or under Seatbelt        | bool or string; path array; bool             | studied           | <https://geminicli.com/docs/reference/configuration> |
| Folder trust              | `security.folderTrust.enabled`; `trustedFolders.json`; `--skip-trust`                              | Untrusted folders get no project settings or hooks | bool                                         | studied           | <https://geminicli.com/docs/reference/configuration> |
| YOLO lock                 | `security.disableYoloMode`                                                                         | Forbids the YOLO approval mode                     | bool                                         | pass-through only | <https://geminicli.com/docs/reference/configuration> |
| Vim mode                  | `general.vimMode`                                                                                  | Vim editing in the input                           | bool                                         | studied           | <https://geminicli.com/docs/reference/configuration> |
| Preferred editor          | `general.preferredEditor`                                                                          | Editor for diffs and `/editor`                     | string (`vscode`, `vim`, `neovim`, `zed`, …) | studied           | <https://geminicli.com/docs/reference/configuration> |
| Session turn cap          | `model.maxSessionTurns`                                                                            | Turns per session                                  | integer, `-1` unlimited                      | studied           | <https://geminicli.com/docs/reference/configuration> |
| Compression               | `model.compressionThreshold`                                                                       | Context fraction that triggers compression         | number, default 0.5                          | studied           | <https://geminicli.com/docs/reference/configuration> |
| Tool-output summarisation | `model.summarizeToolOutput`                                                                        | Per-tool token budgets for summaries               | object                                       | pass-through only | <https://geminicli.com/docs/reference/configuration> |
| Model aliases             | `modelConfigs.{aliases,customAliases}`; `overrides`, `customOverrides`, `modelChains`              | Named model configurations                         | object                                       | studied           | <https://geminicli.com/docs/reference/configuration> |
| Retry budget              | `general.maxAttempts`                                                                              | Request attempts                                   | integer ≤ 10                                 | pass-through only | <https://geminicli.com/docs/reference/configuration> |
| Session retention         | `general.sessionRetention.{enabled,maxAge,maxCount,minRetention}`                                  | Cleanup of saved sessions                          | bool, string, number, string                 | studied           | <https://geminicli.com/docs/reference/configuration> |
| Shell tool                | `tools.shell.*`                                                                                    | PTY shell behaviour                                | mixed                                        | pass-through only | <https://geminicli.com/docs/reference/configuration> |
| Additional directories    | `context.includeDirectories`, `context.loadMemoryFromIncludeDirectories`; `--include-directories`  | Extra workspace roots                              | path array; bool                             | studied           | <https://geminicli.com/docs/reference/configuration> |
| Auto-update               | `general.enableAutoUpdate`                                                                         | Self-update                                        | bool                                         | studied           | <https://geminicli.com/docs/reference/configuration> |
| IDE integration           | `ide.enabled`                                                                                      | Connects to an IDE companion                       | bool                                         | pass-through only | <https://geminicli.com/docs/reference/configuration> |
| Billing                   | `billing.overageStrategy`, `billing.vertexAi.*`                                                    | Behaviour past the quota                           | `ask` \| `always` \| `never`                 | pass-through only | <https://geminicli.com/docs/reference/configuration> |
| Ripgrep                   | `tools.useRipgrep`                                                                                 | Search with `rg`                                   | bool                                         | pass-through only | <https://geminicli.com/docs/reference/configuration> |

Findings: the launcher writes `general.disableAutoUpdate`; the reference now
names `general.enableAutoUpdate`. No output styles, LSP or named profiles.

## Qwen Code

Session-private target: `$QWEN_HOME/settings.json` (JSON), or the session
home's `~/.qwen/settings.json`; `QWEN_CODE_SYSTEM_SETTINGS_PATH` points the
system layer at any file.

| Concept                | Native key / file                                                         | What it does                                      | Type                              | Status            | Source                                                                     |
| ---------------------- | ------------------------------------------------------------------------- | ------------------------------------------------- | --------------------------------- | ----------------- | -------------------------------------------------------------------------- |
| Output style           | `general.outputStyle`; `--output-style`                                   | Concise, Proactive, Explanatory, Learning, custom | string                            | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Checkpointing          | `general.checkpointing.enabled`; `/restore`                               | Snapshot and restore of files and conversation    | bool                              | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/features/checkpointing/> |
| Transcript retention   | `general.cleanupPeriodDays`                                               | Days sessions are kept                            | number, default 30                | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Sandbox                | `tools.sandbox`, `tools.sandboxImage`; `-s`                               | Container sandbox                                 | bool or string; string            | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Execution sandbox      | `tools.executionSandbox {filesystem,network,backend}`                     | OS-level sandbox for tools                        | object                            | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Folder trust           | `security.folderTrust.enabled` (user or system scope)                     | Trust gate for project settings and hooks         | bool                              | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| LSP                    | `tools.lspEnabled`; servers in `.lsp.json`                                | Language-server tools                             | bool; JSON file                   | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Vim mode               | `general.vimMode`                                                         | Vim editing                                       | bool                              | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Preferred editor       | `general.preferredEditor`                                                 | Diff editor                                       | string                            | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Session turn cap       | `model.maxSessionTurns`                                                   | Turns per session                                 | integer, `-1` unlimited           | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Auto-compaction        | `context.autoCompactThreshold`; `model.chatCompression.*`                 | When to compact, what to keep                     | number 0–1, default 0.85; numbers | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Auxiliary models       | `fastModel`, `visionModel`, `compactionModel`, `imageModel`, `voiceModel` | Models for side tasks                             | string                            | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Fallback models        | `modelFallbacks`                                                          | Up to 3 fallback ids                              | comma-separated string            | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Generation config      | `model.generationConfig.*`                                                | Request tuning                                    | object                            | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Providers              | `modelProviders`                                                          | Provider registry                                 | object                            | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Additional directories | `context.includeDirectories`                                              | Extra workspace roots                             | path array                        | studied           | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Shell tool             | `tools.shell.*`                                                           | Shell timeouts and PTY                            | mixed                             | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Auto-update            | `general.enableAutoUpdate`                                                | Self-update                                       | bool                              | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |
| Experimental flags     | `experimental.*`                                                          | Feature toggles                                   | bool                              | pass-through only | <https://qwenlm.github.io/qwen-code-docs/en/users/configuration/settings/> |

Findings: the launcher writes `tools.approvalMode: "yolo"` into the settings
file on every launch, restricted or not (`crates/ah-agents/src/qwen.rs`). The
1.x reference may name checkpointing `general.fileCheckpointing.enabled`
(search snippet, not fetched). Built-in web search was removed in favour of an
MCP server.

## GitHub Copilot CLI

Session-private target: `$COPILOT_HOME/settings.json` (JSONC; the launcher
owns `COPILOT_HOME`). `config.json` in the same directory is internal state:
settings found there are ignored. Also `lsp-config.json`.

| Concept                | Native key / file                                                         | What it does                                      | Type                                              | Status            | Source                                                                                        |
| ---------------------- | ------------------------------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------- | ----------------- | --------------------------------------------------------------------------------------------- |
| Sandbox                | `sandbox.{enabled,allowBypass,auth.git,auth.gh,credentials}`; `--sandbox` | OS sandbox for shell, MCP and LSP servers, tools  | bools; object                                     | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Sandbox policy         | `sandbox.userPolicy.network.*`, `sandbox.userPolicy.filesystem.*`         | Network and filesystem rules in the sandbox       | bools; string arrays                              | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| URL allow and deny     | `allowedUrls`, `deniedUrls`; `--allow-url`, `--deny-url`                  | Fetch domains without asking, or never            | string arrays                                     | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Folder trust           | `trustedFolders`; `--trust-folder`; `COPILOT_ALLOW_ALL`                   | Gates repository hooks, MCP servers and plugins   | path array                                        | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>    |
| Additional directories | `--add-dir`; `--allow-all-paths`                                          | File access outside the working directory         | flag, repeatable                                  | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>    |
| Start mode, autopilot  | `defaultMode`; `--max-autopilot-continues`; `continueOnAutoMode`          | Start mode and autonomous continuation            | `interactive` \| `plan` \| `autopilot`; int; bool | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Auto model tier        | `autoTier`                                                                | Routing tier when `model` is `auto`               | `efficiency` \| `balance` \| `intelligence`       | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Editor mode            | `editorMode`                                                              | Vim editing in the composer                       | `normal` \| `vim`                                 | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Ask-user tool          | `askUser`; `--no-ask-user`                                                | Whether the agent may ask clarifying questions    | bool, default `true`                              | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| LSP                    | `lsp-config.json`; `copilot lsp`                                          | Language-server definitions                       | JSON file                                         | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Bring-your-own-key     | `providers.json`; `COPILOT_PROVIDER_*`                                    | Custom model providers                            | JSON file; env                                    | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>    |
| Auto-update            | `autoUpdate`, `autoUpdatesChannel`; `--no-auto-update`                    | Self-update and channel                           | bool; `stable` \| `prerelease`                    | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Streaming              | `stream`                                                                  | Streamed responses                                | bool                                              | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Secret redaction       | `--secret-env-vars`                                                       | Redacts variables from shell and MCP environments | variable names                                    | studied           | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>    |
| `BASH_ENV`             | `bashEnv`                                                                 | Honour `BASH_ENV` in shells                       | bool                                              | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Subagent limits        | `subagents.{maxConcurrency,maxDepth,agents.<name>.*}`                     | Fan-out limits, per-agent model                   | numbers; object                                   | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Experimental, logging  | `experimental`, `logLevel`                                                | Experimental features; log verbosity              | bool; enum                                        | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |
| Rendering              | `screenReader`, `renderMarkdown`, `compactPaste`, `banner`                | Accessibility and rendering                       | bool or enum                                      | pass-through only | <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> |

Findings: the launcher writes `theme: "dark"` and `trusted_folders` into
`config.json`, where settings are ignored and `dark` is not a theme. The docs
now give `COPILOT_AUTO_UPDATE=false` as the environment form of
`--no-auto-update`. No output styles, checkpointing or named profiles.

## Cursor CLI

Session-private target: `$CURSOR_CONFIG_DIR/cli-config.json` (JSON; the
launcher's session home moves it to `$XDG_CONFIG_HOME/cursor/`), plus
`sandbox.json` in the same directory. Cursor no longer publishes the
`cli-config.json` schema (the page redirects to Grok Build's): rows marked
"bundle" come from the zod schema of `cursor-agent` 2026.05.09, read and not
run. An unknown or invalid value makes the CLI discard the whole file.

| Concept                  | Native key / file                                                                                  | What it does                            | Type                                                                      | Status            | Source                                                                   |
| ------------------------ | -------------------------------------------------------------------------------------------------- | --------------------------------------- | ------------------------------------------------------------------------- | ----------------- | ------------------------------------------------------------------------ |
| Sandbox                  | `sandbox.mode`; `--sandbox`                                                                        | Shell tools in the OS sandbox           | `disabled` \| `enabled`                                                   | studied           | <https://docs.grok.com/build/agents-window/reference/sandbox.md>; bundle |
| Sandbox network          | `sandbox.networkAccess`, `sandbox.networkAllowlist`                                                | Network policy in the sandbox           | `user_config_only` \| `user_config_with_defaults` \| `allow_all`; strings | studied           | bundle                                                                   |
| Sandbox policy file      | `sandbox.json` (`type`, `additionalReadwritePaths`, `additionalReadonlyPaths`, `networkPolicy`, …) | Filesystem and network boundary         | JSON object                                                               | studied           | <https://docs.grok.com/build/agents-window/reference/sandbox.md>         |
| Per-launch sandbox paths | `--allow-paths`, `--readonly-paths`, `--blocked-patterns`                                          | Extra paths for one run                 | comma-separated                                                           | pass-through only | bundle                                                                   |
| Workspace trust          | `--trust`; `.cursor/.workspace-trusted`                                                            | Skips the trust prompt                  | flag; file                                                                | studied           | bundle; `crates/ah-agents/src/cursor.rs`                                 |
| Native approval mode     | `approvalMode`; `--force`, `--yolo`                                                                | Gate on non-allow-listed shell commands | `allowlist` \| `unrestricted`                                             | pass-through only | bundle                                                                   |
| Rewind                   | `rewind`                                                                                           | Enables restoring an earlier turn       | bool, default `false`                                                     | pass-through only | bundle                                                                   |
| Worktrees                | `.cursor/worktrees.json` (`setup-worktree`, `-unix`, `-windows`); `-w`, `--worktree-base`          | Setup commands for a new worktree       | string array or script path                                               | studied           | <https://docs.grok.com/build/agents-window/configuration/worktrees.md>   |
| Vim mode                 | `editor.vimMode`; `editor.defaultBehavior`                                                         | Vim keys; open in IDE or agent          | bool; `ide` \| `agent`                                                    | studied           | bundle                                                                   |
| Display                  | `display.{showLineNumbers,showThinkingBlocks,showStatusIndicators}`                                | Transcript rendering                    | bool                                                                      | pass-through only | bundle                                                                   |
| Hints                    | `hints`, `suggestNextPrompt`                                                                       | Tips and suggested prompts              | bool                                                                      | pass-through only | bundle                                                                   |
| HTTP/1.1 transport       | `network.useHttp1ForAgent`; `--http-version`                                                       | HTTP/1.1 for the agent stream           | bool                                                                      | studied           | bundle                                                                   |
| Web-fetch allow-list     | `webFetchDomainAllowlist`                                                                          | Domains fetched without asking          | string array                                                              | pass-through only | bundle                                                                   |
| Bedrock                  | `bedrock.*`                                                                                        | Models through AWS Bedrock              | object                                                                    | pass-through only | bundle                                                                   |
| Release channel          | `channel`                                                                                          | Update channel                          | enum                                                                      | pass-through only | bundle                                                                   |
| Privacy cache            | `privacyCache`                                                                                     | Cached account privacy state            | object (server-owned)                                                     | pass-through only | bundle                                                                   |

Findings: with a custom endpoint or file credentials, the launcher rewrites
`sandbox`, `approvalMode` and `permissions` in `cli-config.json`. The GUI
launcher (`cursor`) keeps its settings in the application's VS Code
`settings.json`, which this survey does not cover.

## OpenCode

Session-private target: a session file named by `OPENCODE_CONFIG`, or the
inline `OPENCODE_CONFIG_CONTENT` (highest precedence; the launcher already
uses it for a custom endpoint, so the two are merged). Client settings live in
`cli.json` (V2, `OPENCODE_CLI_CONFIG_CONTENT`) or `tui.json` (V1,
`OPENCODE_TUI_CONFIG`). Agent Harbor launches 1.19.5 (V1); V2 (2.4.4) renamed
`snapshot` → `snapshots`, `autoupdate` → `update`, `tui.json` → `cli.json`,
and accepts `lsp` without running it
(<https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/migrate-v1.mdx>).

| Concept               | Native key / file                                                             | What it does                                           | Type                             | Status            | Source                                                                                                   |
| --------------------- | ----------------------------------------------------------------------------- | ------------------------------------------------------ | -------------------------------- | ----------------- | -------------------------------------------------------------------------------------------------------- |
| Snapshots and undo    | `snapshots` (V1 `snapshot`)                                                   | Internal-git snapshots behind `/undo` and `/redo`      | bool, default `true`             | studied           | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Formatters            | `formatter` (`disabled`, `command` with `$FILE`, `environment`, `extensions`) | Formatters run after an edit                           | bool or object                   | studied           | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/formatters.mdx> |
| LSP                   | `lsp`                                                                         | Language servers for diagnostics                       | bool or object                   | studied           | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/v1/content/config.mdx>  |
| Auto-update           | `update` (V1 `autoupdate`)                                                    | Update checks and installation                         | `disable` \| `notify` \| `auto`  | studied           | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Session sharing       | `share`                                                                       | Whether sessions can be shared as public links         | `manual` \| `auto` \| `disabled` | studied           | <https://github.com/anomalyco/opencode/blob/dev/packages/schema/src/config.ts>                           |
| Compaction            | `compaction.{auto,keep.tokens,buffer}` (V1 `prune`, `reserved`)               | Auto-compaction near the context limit                 | bool; int; `"15%"` or int        | studied           | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/compaction.mdx> |
| Shell                 | `shell`                                                                       | Shell for the terminal and shell tool                  | string                           | studied           | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Keybinds              | `keybinds.<command>`, `keybinds.leader` in `cli.json` (V1 `tui.json`)         | Terminal shortcuts                                     | table of binding strings         | studied           | <https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/content/cli/config.mdx>           |
| Watcher ignore        | `watcher.ignore`                                                              | Globs that do not trigger file-change updates          | string array                     | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Tool output limits    | `tool_output.{max_lines,max_bytes}`                                           | Truncation of tool results                             | int                              | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Media limits          | `media.image` (V1 `attachment`)                                               | Image resizing and rejection                           | object                           | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Web search provider   | `websearch.provider`                                                          | Search backend                                         | string                           | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Cache warming         | `warming`                                                                     | Requests that keep the prompt cache warm (cost tokens) | bool or object                   | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Worktree directory    | `worktree.directory`                                                          | Parent directory of new worktrees                      | path                             | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| References            | `references` (V1 `reference`)                                                 | Named external directories or repositories as context  | object                           | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Automations, timezone | `automations`, `timezone`                                                     | Timed and pushed prompts; schedule timezone            | bool; IANA name                  | pass-through only | <https://github.com/anomalyco/opencode/blob/dev/packages/schema/src/config.ts>                           |
| Server (V1)           | `server.{port,hostname,mdns,mdnsDomain,cors}`                                 | The `serve` and `web` listener                         | object                           | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/v1/content/config.mdx>  |
| Client presentation   | `cli.json` `session.*`, `tabs.*`, `diffs.*`, `mouse`, `scroll.*`, `prompt.*`  | Terminal-client behaviour                              | enums, bools                     | pass-through only | <https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/content/cli/config.mdx>           |
| Experimental          | `experimental.*`                                                              | Unstable toggles                                       | object                           | pass-through only | <https://raw.githubusercontent.com/anomalyco/opencode/dev/services/site/src/docs/content/config.mdx>     |
| Compatibility reading | `OPENCODE_DISABLE_PROJECT_CONFIG`, `OPENCODE_DISABLE_CLAUDE_CODE(_SKILLS)`    | Ignore project configuration or `.claude/` files       | environment flags                | pass-through only | <https://github.com/anomalyco/opencode/blob/dev/packages/cli/src/server-process.ts>                      |

Findings: the launcher's inline configuration still uses V1 names
(`provider`, `npm`, `options`, `.opencode/plugin/`). `cli.json`
`session.permissions = "autoaccept"` bypasses approval.

## Amp

Session-private target: `--settings-file <path>` (flat dotted JSON keys such
as `"amp.showCosts"`), or the session home's `~/.config/amp/settings.json`,
which the launcher's `XDG_CONFIG_HOME` already selects. Workspace files cannot
set `amp.url`, `amp.proxy`, `amp.mcpPermissions` or `amp.dangerouslyAllowAll`.

| Concept                | Native key / file                                                     | What it does                                     | Type                           | Status            | Source                                      |
| ---------------------- | --------------------------------------------------------------------- | ------------------------------------------------ | ------------------------------ | ----------------- | ------------------------------------------- |
| Update mode            | `amp.updates.mode`; `AMP_SKIP_UPDATE_CHECK`                           | Install, warn about, or skip updates             | `auto` \| `warn` \| `disabled` | studied           | <https://ampcode.com/docs/cli/settings>     |
| Show costs             | `amp.showCosts`                                                       | Thread cost display                              | bool, default `true`           | studied           | <https://ampcode.com/docs/cli/settings>     |
| Disable tools          | `amp.tools.disable` (`builtin:` prefix, globs)                        | Hides tools from the agent                       | string array                   | studied           | <https://ampcode.com/docs/cli/settings>     |
| Keymap                 | `amp.keymap`                                                          | Key bindings                                     | object                         | studied           | <https://ampcode.com/docs/cli/settings>     |
| Vim mode               | `amp.terminal.vimMode`                                                | Vim editing in the prompt                        | bool                           | studied           | <https://ampcode.com/docs/cli/settings>     |
| Terminal behaviour     | `amp.terminal.copyOnSelect`, `amp.terminal.detailsExpandedByDefault`  | Copy on select; expanded details                 | bool                           | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| Fuzzy always-include   | `amp.fuzzy.alwaysIncludePaths`                                        | Globs searched even when git-ignored             | string array                   | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| Skills loading         | `amp.skills.{path,disableClaudeCodeSkills,disableGlobalAgentsSkills}` | Extra skill directories; compatibility reading   | string; bool                   | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| Auto-archive           | `amp.thread.autoArchiveOnQuit`                                        | Archive open threads at exit                     | bool                           | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| Remote thread creation | `amp.remoteThreadCreation.enabled`                                    | ampcode.com may open threads in the local client | bool, default `false`          | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| Runner                 | `amp.runner.autoUpdate.enabled`, `amp.runner.env.enabled`             | Runner self-update; injected server secrets      | bool                           | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| MCP server policy      | `amp.mcpPermissions` (user or managed only)                           | Allow or reject MCP servers by URL or command    | array of rules                 | pass-through only | <https://ampcode.com/docs/cli/settings>     |
| Toolboxes              | `AMP_TOOLBOX=<dir>`                                                   | Executables in the directory become tools        | path                           | pass-through only | <https://ampcode.com/news/toolboxes>        |
| Execute-mode options   | `--fast`, `--plugin-ready-timeout`, `--executor`                      | Per-run behaviour                                | flags                          | pass-through only | <https://ampcode.com/docs/cli/execute-mode> |
| Proxy and CA           | `amp.proxy` (user only), `NODE_EXTRA_CA_CERTS`                        | Outbound network                                 | string                         | pass-through only | <https://ampcode.com/docs/cli/settings>     |

Findings: the models documentation no longer mentions modes or `--mode`; it
describes a model selector with an effort setting, so the effort mapping in
[Session-Settings.md](../../../specs/Shared-Agent-Configuration/Session-Settings.md)
needs re-measuring. Toolboxes appear only in a 2025 announcement and may be
superseded by plugins.

## Goose

Session-private target: the session home's `~/.config/goose/config.yaml`
(YAML), or an environment variable of the same name (environment outranks the
file). The launcher removes `GOOSE_PATH_ROOT` and isolates through `HOME` and
the XDG variables; `goose run --no-profile` does not load `config.yaml`
extensions.

| Concept                | Native key / file                                                                                 | What it does                                             | Type                        | Status            | Source                                                                                                         |
| ---------------------- | ------------------------------------------------------------------------------------------------- | -------------------------------------------------------- | --------------------------- | ----------------- | -------------------------------------------------------------------------------------------------------------- |
| Built-in extensions    | `extensions.<name>{type: builtin,enabled,timeout,available_tools}`; `--with-builtin`              | Goose's built-in tool sets and per-extension tool filter | YAML map                    | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/config-files.md>            |
| Recipes                | `slash_commands[{command,recipe_path}]`; `GOOSE_RECIPE_PATH`, `GOOSE_RECIPE_GITHUB_REPO`          | Reusable YAML tasks, also slash commands                 | list; path list; `org/repo` | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Max turns              | `GOOSE_MAX_TURNS`, `GOOSE_SUBAGENT_MAX_TURNS`                                                     | Turns without user input before stopping                 | int, default 1000           | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Auto-compaction        | `GOOSE_AUTO_COMPACT_THRESHOLD`, `GOOSE_AUTO_COMPACT_TOKEN_LIMIT`                                  | Compact when the context is this full                    | float 0–1 (0 disables); int | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/config-files.md>            |
| Context limit          | `GOOSE_CONTEXT_LIMIT`, `GOOSE_INPUT_LIMIT`                                                        | Override the model's context window                      | int                         | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Tool deferral          | `GOOSE_TOOL_DEFERRAL`, `GOOSE_TOOL_DEFERRAL_ALWAYS_LOAD`                                          | Publish tool names only; load schemas on demand          | enum; list                  | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/config-files.md>            |
| Tool shim              | `GOOSE_TOOLSHIM`, `GOOSE_TOOLSHIM_OLLAMA_MODEL`                                                   | Tool calls for models without native tools               | bool; model                 | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/config-files.md>            |
| Context file names     | `CONTEXT_FILE_NAMES`                                                                              | Which hint files load                                    | JSON string array           | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Per-turn injected text | `GOOSE_MOIM_MESSAGE_TEXT`, `GOOSE_MOIM_MESSAGE_FILE`                                              | Text injected every turn                                 | string; path                | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Shell                  | `GOOSE_SHELL`; `GOOSE_SEARCH_PATHS`                                                               | Shell of the developer tool; extra `PATH` directories    | string; path list           | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Prompt-injection check | `SECURITY_PROMPT_ENABLED`, `SECURITY_PROMPT_THRESHOLD`, `SECURITY_PROMPT_CLASSIFIER_*`            | Detects harmful commands                                 | bool; float; strings        | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/config-files.md>            |
| Adversary mode         | `~/.config/goose/adversary.md`                                                                    | A reviewer agent that can block tool calls               | Markdown file               | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/security/adversary-mode.md> |
| Client display         | `GOOSE_CLI_MIN_PRIORITY`, `GOOSE_CLI_SHOW_COST`, `GOOSE_CLI_SHOW_THINKING`, `GOOSE_PROMPT_EDITOR` | Verbosity, cost, reasoning, external editor              | float; bool; bool; command  | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Session naming         | `GOOSE_DISABLE_SESSION_NAMING`                                                                    | Skips the model call that titles sessions                | flag                        | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Keyring                | `GOOSE_DISABLE_KEYRING`                                                                           | Secrets in `secrets.yaml` instead of the OS keyring      | flag                        | studied           | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |
| Sampling and cache     | `GOOSE_TEMPERATURE`, `GOOSE_MAX_TOKENS`, `GOOSE_CACHE_TTL`                                        | Temperature, output cap, cache lifetime                  | float; int; `5m` \| `1h`    | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/config-files.md>            |
| Subagent concurrency   | `GOOSE_MAX_CONCURRENT_SUBAGENTS`                                                                  | Parallel subagents                                       | int, default 5              | pass-through only | <https://raw.githubusercontent.com/aaif-goose/goose/main/documentation/docs/guides/environment-variables.md>   |

Findings: the lead/worker planner (`GOOSE_LEAD_*`, `GOOSE_PLANNER_*`) is gone
from the documentation and the source. Goose has no sandbox and no folder
trust. The first-run `config.yaml` writer runs only in the end-to-end harness,
so an interactive launch in a fresh session home shows the setup wizard.

## Crush

No Agent Harbor launcher (no `AgentSoftware` variant). Session-private
target: a session `crushrc` named by `CRUSH_GLOBAL_CONFIG` (a Bash script that
Crush executes); a project `.crushrc` still overrides it. `crush.json` is
deprecated.

| Concept                  | Native key (`crushrc` → `crush.json`)                                                             | What it does                                      | Type                                    | Status            | Source                                                                                        |
| ------------------------ | ------------------------------------------------------------------------------------------------- | ------------------------------------------------- | --------------------------------------- | ----------------- | --------------------------------------------------------------------------------------------- |
| Start mode               | `option default-mode` → `options.default_mode`                                                    | `normal`, `yolo`, `sysadmin` or `plan`            | enum                                    | studied           | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Dangerous-command list   | `permissions safe\|block\|unblock <cmd>`                                                          | Edits the built-in block and auto-run lists       | command strings                         | studied           | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/03-permissions.md>       |
| LSP                      | `lsp add <name> --command … --args … --env …` → `lsp.<name>`; `option auto-lsp`                   | Language servers; auto-start known ones           | object; bool                            | studied           | <https://github.com/charmbracelet/crush/blob/main/docs/integrations/02-lsps.md>               |
| Prompt overrides         | `option prompt <coder\|task\|plan\|summary\|title\|initialize> <path>` → `options.prompts.<name>` | Replaces built-in prompts (Go templates)          | path                                    | studied           | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Auto-summarize           | `option auto-summarize` → `options.disable_auto_summarize` (negated)                              | Compaction of long conversations                  | bool, default `true`                    | studied           | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Context paths            | `option context-path`, `option global-context-path`, `option initialize-as`                       | Extra context files; the file `crush init` writes | list; string                            | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Coreutils                | `option coreutils`                                                                                | Built-in or system coreutils for the shell tool   | `turtle` \| `system` \| `auto` \| `off` | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Subagents switch         | `option subagents false`                                                                          | Removes the agent-spawning tools                  | bool                                    | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Request timeout          | `option request-timeout`                                                                          | Model inactivity timeout                          | int seconds                             | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Background jobs          | `option max-background-jobs`                                                                      | Concurrent background shell jobs                  | int                                     | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Cache warming            | `option cache-warming`, `cache-warming-interval`                                                  | Keeps the prompt cache warm during long tools     | bool; int                               | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Provider catalog updates | `option provider-auto-update`, `option default-providers`; `CATWALK_URL`                          | Updates or disables the built-in provider catalog | bool; URL                               | studied           | <https://github.com/charmbracelet/crush/blob/main/docs/reference/02-environment-variables.md> |
| GPG pinentry             | `option pinentry-integrated`, `pinentry-cache-timeout`                                            | Passphrase dialog for signed commits              | bool; int                               | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Client presentation      | `option ui compact\|diff\|transparent\|mouse\|…`                                                  | Layout, diff style, mouse                         | bool, enum, int                         | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |
| Debug                    | `option debug`                                                                                    | Debug logging                                     | bool                                    | pass-through only | <https://github.com/charmbracelet/crush/blob/main/docs/configuration/05-options.md>           |

Findings: a `crushrc` is executed, so it is code, not data. In client/server
mode every session in a directory shares one workspace.

## Antigravity CLI (agy)

Session-private target: the session home's
`~/.gemini/antigravity-cli/settings.json` (JSON; the launcher replaces it
whole, so user values are merged into the launcher's object), or
`agy --settings '<json>'` (one session, never saved; unknown top-level keys
refused, nested values checked only after login). Key bindings are a sibling
`keybindings.json`.

| Concept                 | Native key / file                                                               | What it does                                                       | Type                                                     | Status            | Source                                           |
| ----------------------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------------ | -------------------------------------------------------- | ----------------- | ------------------------------------------------ |
| Terminal sandbox        | `enableTerminalSandbox`; `--sandbox`                                            | Agent commands under OS containment, no network by default         | bool, default `false`                                    | studied           | <https://antigravity.google/docs/sandbox>        |
| Tool-permission posture | `toolPermission`                                                                | `request-review`, `proceed-in-sandbox`, `strict`, `always-proceed` | enum                                                     | studied           | <https://antigravity.google/docs/settings>       |
| Artifact review         | `artifactReviewPolicy`                                                          | Whether plans and artifacts wait for review                        | `asks-for-review` \| `agent-decides` \| `always-proceed` | studied           | <https://antigravity.google/docs/settings>       |
| Folder trust            | `trustedWorkspaces`                                                             | Trusted folders                                                    | path array                                               | studied           | <https://antigravity.google/docs/settings>       |
| Non-workspace access    | `allowNonWorkspaceAccess`; `--add-dir`                                          | Tools may touch paths outside the workspace                        | bool, default `false`                                    | studied           | <https://antigravity.google/docs/settings>       |
| Sandbox proxy           | `sandboxProxy.http.{address,certFile,username,password}`                        | HTTP proxy for sandboxed commands                                  | object                                                   | pass-through only | <https://antigravity.google/docs/settings>       |
| Custom models, provider | `customModelsConfig.customModels`, `modelProvider`, `gcp.{project,location}`    | Custom model list, API-key provider, Vertex project                | object; string                                           | pass-through only | <https://antigravity.google/docs/settings>       |
| Credits overage         | `useG1Credits`                                                                  | Spend AI credits after the quota                                   | bool                                                     | pass-through only | <https://antigravity.google/docs/settings>       |
| Verbosity               | `verbosity`                                                                     | Transcript detail                                                  | `high` \| `medium` \| `low`                              | studied           | <https://antigravity.google/docs/settings>       |
| Editor mode             | `editorMode`, `vimInsertFirst`, `editor`                                        | Vim editing; external editor                                       | `default` \| `vim`; bool; string                         | studied           | <https://antigravity.google/docs/settings>       |
| Key bindings            | `keybindings.json`                                                              | Remaps keys (`[]` disables)                                        | JSON map                                                 | pass-through only | <https://antigravity.google/docs/settings>       |
| Screen mode             | `altScreenMode`, `clearScrollbackOnResize`, `copyOnSelect`, `useTerminalCursor` | Alternate screen or inline rendering                               | enum; bool                                               | pass-through only | <https://antigravity.google/docs/settings>       |
| Follow-up queueing      | `queuedMessages`                                                                | Mid-turn messages queue or send at once                            | `queue` \| `send-immediately`                            | pass-through only | <https://antigravity.google/docs/settings>       |
| Prompt history          | `historySize`                                                                   | Prompt history length                                              | int (`-1` all)                                           | studied           | <https://antigravity.google/docs/settings>       |
| Tips and surveys        | `showTips`, `showFeedbackSurvey`, `hideActiveItems`, `pickerGrouping`           | Interface noise                                                    | bool; enum                                               | pass-through only | <https://antigravity.google/docs/settings>       |
| Terminal title          | `title.{command,type,enabled}`                                                  | Command-driven terminal title                                      | object                                                   | pass-through only | <https://antigravity.google/docs/settings>       |
| Rewind                  | `/rewind`, `/undo`; no setting                                                  | Conversation-only rollback                                         | none                                                     | pass-through only | <https://antigravity.google/docs/cli/reference/> |
| Print-mode bounds       | `--print-timeout`, `--json-schema`, `disableSlashCommands`                      | Headless time limit, structured output, literal `/`                | flag; bool                                               | pass-through only | <https://antigravity.google/docs/cli/reference/> |

Findings: the launcher seeds `enableTelemetry: false`, which the settings page
says is an account setting (and `--settings` refuses as unknown). It pins
`enableTerminalSandbox: false` but not `agentMode`, and `agentMode = "auto"`
turns the sandbox back on.

## Grok Build

Session-private target: `$GROK_HOME/config.toml` (TOML; the launcher owns
`GROK_HOME`), with siblings `sandbox.toml`, `lsp.json` and
`trusted_folders.toml`. `GROK_CONFIG` / `GROK_CONFIG_PATH` overlay an
allow-listed subset of keys. The bundled 1.0.77 user guide
(`~/.grok/docs/user-guide/`) is ahead of the online reference, so rows cite
it where the online page lacks the key.

| Concept                  | Native key / file                                                                                  | What it does                                               | Type                                                                  | Status            | Source                                                                                |
| ------------------------ | -------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- | --------------------------------------------------------------------- | ----------------- | ------------------------------------------------------------------------------------- |
| Sandbox profile          | `[sandbox] profile`; `--sandbox`; `GROK_SANDBOX`                                                   | Kernel filesystem and network confinement                  | `off` \| `workspace` \| `devbox` \| `read-only` \| `strict` \| custom | studied           | <https://docs.grok.com/build/features/sandbox>                                        |
| Custom sandbox profiles  | `sandbox.toml` `[profiles.<name>] extends, restrict_network, deny`                                 | Named profiles with kernel-enforced deny lists             | TOML table                                                            | studied           | <https://docs.grok.com/build/features/sandbox>                                        |
| Sandbox auto-allow       | `[sandbox] auto_allow_bash`                                                                        | No bash prompts while a profile is active                  | bool                                                                  | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Folder trust             | `trusted_folders.toml`; `[folder_trust] enabled`; `--trust`                                        | One gate for project MCP, LSP, hooks, instructions, skills | file; bool                                                            | studied           | bundled guide `10-hooks.md`                                                           |
| LSP                      | `lsp.json`; `[features] lsp_tools`                                                                 | Diagnostics and an `lsp` tool                              | JSON; bool                                                            | studied           | <https://docs.grok.com/build/settings/reference>; bundled guide `05-configuration.md` |
| Auto-compaction          | `[session] auto_compact_threshold_percent`; `[features] compaction_mode`, `compaction_detail`      | When and how context is compacted                          | int 0–100; enum                                                       | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Session retention        | `[storage] cleanup_ttl_days`                                                                       | Deletes idle sessions after N days                         | int                                                                   | pass-through only | bundled guide `26-config-reference.md`                                                |
| Worktrees                | `[hints] new_session_worktree_mode`, `fork_worktree_mode`; `--worktree`                            | Per-session git worktree                                   | `ask` \| `always` \| `never`                                          | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Rewind confirmation      | `[ui] confirm_before_rewind`                                                                       | Confirms conversation-only `/rewind`                       | bool                                                                  | pass-through only | bundled guide `17-sessions.md`                                                        |
| Subagents                | `[subagents] enabled`; `max_concurrent`, `max_depth`, `models.<name>`                              | Subagent switch and limits                                 | bool; int; table                                                      | studied           | bundled guide `26-config-reference.md`                                                |
| Bash tool limits         | `[toolset.bash] timeout_secs`, `max_timeout_secs`, `output_byte_limit`                             | Shell timeouts and capture                                 | int                                                                   | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Shell environment policy | `[shell_environment_policy] inherit, include_only, exclude, set`                                   | Variables the shell inherits                               | table                                                                 | pass-through only | bundled guide `26-config-reference.md`                                                |
| `.envrc` loading         | `[session] load_envrc`                                                                             | Injects `.envrc` variables into bash                       | bool, default `true`                                                  | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Web tools                | `[features] web_fetch`; `disable_web_search`; `[toolset.web_fetch] allowed_domains`                | Web search and fetch, domain lists                         | bool; string array                                                    | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Auto-update              | `[cli] auto_update`, `channel`; `GROK_DISABLE_AUTOUPDATER`                                         | Updater and channel                                        | bool; enum                                                            | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Gitignore respect        | `[tools] respect_gitignore`                                                                        | Search and read tools skip git-ignored files               | bool, default `false`                                                 | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Goal mode, workflows     | `[goal] enabled`; `[workflows] enabled`                                                            | `/goal`; `.grok/workflows` scripts                         | bool                                                                  | studied           | <https://docs.grok.com/build/settings/reference>                                      |
| Screen mode, vim keys    | `[ui] screen_mode`; `[keys] vim`; `[ui] compact_mode`, `show_thinking_blocks`                      | Rendering; vim navigation                                  | `fullscreen` \| `minimal`; `off` \| `nav`; bool                       | studied           | <https://docs.grok.com/build/settings>                                                |
| Follow-up behaviour      | `[ui] follow_up_behavior`, `combine_queued_prompts`                                                | Mid-turn message routing                                   | `queue` \| `steer`; bool                                              | pass-through only | bundled guide `26-config-reference.md`                                                |
| Custom models            | `[model.<id>] model, base_url, env_key, temperature, …`; `[models] disabled_models, hidden_models` | Extra models and sampling defaults                         | TOML tables                                                           | studied           | <https://docs.grok.com/build/settings>                                                |
| OpenTelemetry export     | `[telemetry] otel_*`                                                                               | The user's own trace export                                | table                                                                 | pass-through only | bundled guide `26-config-reference.md`                                                |
| Managed policy           | `managed_config.toml`, `requirements.toml`, `/etc/grok/`                                           | Fleet defaults and pins                                    | TOML                                                                  | pass-through only | <https://docs.grok.com/build/settings>                                                |

Findings: [Grok-Build.md](../../../specs/3rd-Party-Agents/Grok-Build.md) says
`/rewind` restores files; the 1.0.77 guide says it does not. The launcher's
`[hints] project_picker_disabled` is not in the 1.0.77 reference.

## Muse

No vendor documentation exists. Rows cite
[Muse.md](../../../specs/3rd-Party-Agents/Muse.md) and the "settings" skill
embedded in the 1.4.15 binary (read with `strings`, not run). Session-private
target: `$XDG_CONFIG_HOME/muse/settings.json` of the session home (JSON,
`schema_version: 1`, unknown keys refused), or `-c KEY=JSON` per leaf.

| Concept                  | Native key / file                                                                                    | What it does                                           | Type                                                           | Status            | Source                  |
| ------------------------ | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------ | -------------------------------------------------------------- | ----------------- | ----------------------- |
| OS sandbox               | on by default; `--disable-sandbox`; `--sandbox-network restricted\|enabled\|proxy-only`              | Confines shell tools and egress                        | flag; enum                                                     | studied           | Muse.md; binary         |
| Permission profiles      | `--permission-profile`; `permissions.default_profile`                                                | Named filesystem, network and approval bundles         | `:read-only` \| `:ask-me` \| `:auto-review` \| `:unrestricted` | studied           | Muse.md; binary         |
| Approval judge           | `--approval-judge on\|off`; `MUSE_DISABLE_APPROVAL_JUDGE`                                            | A model call that decides approvals                    | enum                                                           | studied           | Muse.md                 |
| Workspace trust          | `--trust-workspace`; `trust.json`                                                                    | Untrusted workspace loads no rules, skills, delegation | flag; file                                                     | studied           | Muse.md                 |
| Foreign personal context | `context.foreign_personal_rules`, `context.foreign_personal_skills`; `--no-foreign-personal-context` | Imports Claude and Codex rules and skills              | bool                                                           | studied           | Muse.md; binary         |
| Reminder agents          | `--disable-reminders`                                                                                | Background reminders that make model calls             | flag                                                           | pass-through only | Muse.md                 |
| Worktree                 | `--worktree off\|create\|existing`, `--worktree-base`                                                | Per-session git worktree                               | enum                                                           | studied           | Muse.md                 |
| Compaction               | `context_compaction.{soft_threshold,hard_threshold,…}`                                               | Compaction triggers                                    | number; bool                                                   | pass-through only | Muse.md; binary         |
| Run bounds               | `--max-model-steps`, `--max-tool-output-bytes`                                                       | Step and output caps                                   | int                                                            | pass-through only | Muse.md                 |
| Presets                  | `--preset`; `presets`                                                                                | Named run presets                                      | string; object                                                 | pass-through only | Muse.md; binary         |
| Web tools                | `tools.web_search`, `tools.web_fetch.enabled`; `--disable-web-tools`                                 | Web tool switches                                      | bool                                                           | pass-through only | Muse.md; binary         |
| Client display           | `tui.reasoning_summaries`, `tui.verbose_output`; `tui.editor_mode`, `tui.keymap`                     | Reasoning summaries, verbosity; editor                 | bool; `less` \| `edits` \| `more`                              | studied           | binary (settings skill) |
| Session retention        | `session_retention_days`                                                                             | Prunes old sessions                                    | int                                                            | pass-through only | binary                  |
| Endpoint transport       | `endpoint_transport.{base_url,proxy,ca_bundle,http_headers}`                                         | Provider endpoint, proxy, CA                           | object                                                         | pass-through only | Muse.md                 |
| Enterprise planes        | system file, macOS managed preferences                                                               | Managed defaults and policy                            | document                                                       | pass-through only | Muse.md                 |

Findings: only four settings keys are a documented contract of the embedded
skill (`reasoning_effort`, `tui.reasoning_summaries`, `tui.verbose_output`,
`tui.terminal_background`); the others are serde field names.

## ZCode

Never run (`zcode` opens the desktop application). Session-private target:
`cli/config.json` under `$ZCODE_DATA_BASE_DIR/.zcode/` of the session home
(JSON); `v2/provider_config.json` holds providers. No settings flag. ZCode
also loads `.env` files from the working directory's parents.

| Concept              | Native key / file                                                    | What it does                                     | Type                                   | Status            | Source                                                                                     |
| -------------------- | -------------------------------------------------------------------- | ------------------------------------------------ | -------------------------------------- | ----------------- | ------------------------------------------------------------------------------------------ |
| Guarded mode         | `--mode guarded`                                                     | Permissive, but dangerous commands need approval | flag value                             | studied           | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/05-permissions.md>   |
| Feature switches     | `features.{mcp,subagent,skill}`, `plugins.enabled`, `skills.enabled` | Turns whole subsystems on or off                 | bool                                   | studied           | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/03-config.md>        |
| Workflow mode        | `--workflow-mode`                                                    | Workflow orchestration                           | `disabled` \| `onDemand` \| `alwaysOn` | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/02-cli-reference.md> |
| Background subagents | `--agent-always-background`                                          | Subagents always in the background               | `on` \| `off`                          | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/02-cli-reference.md> |
| Tool removal         | `--disallowed-tools`                                                 | Removes whole tools                              | names                                  | studied           | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/02-cli-reference.md> |
| Goal mode            | `--target`, `--target-replace`                                       | A session goal                                   | string                                 | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/02-cli-reference.md> |
| Locale               | `ui.locale`; `--locale`                                              | Interface language                               | `auto` \| `en-US` \| `zh-CN`           | studied           | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/03-config.md>        |
| Stream idle timeout  | `modelStream.idleTimeoutMs`                                          | Streaming idle timeout                           | int ms                                 | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/03-config.md>        |
| Proxy and CA         | `network.httpProxy`; `ZCODE_HTTP_PROXY`, `ZCODE_AGENT_CA_CERT`       | Egress proxy and CA                              | string                                 | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/03-config.md>        |
| Tool concurrency     | `ZCODE_MAX_TOOL_CONCURRENCY`                                         | Parallel tool cap                                | int                                    | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/03-config.md>        |
| Memory use           | `memory.use`                                                         | Use stored memory                                | bool                                   | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/03-config.md>        |
| Browser use          | `--browser-use=headless`, `--browser-executable`                     | A headless browser managed by the CLI            | flag                                   | pass-through only | <https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/docs/usage/02-cli-reference.md> |
| Hook trust           | `zcode hooks trust grant`                                            | Project hooks need a trusted digest              | CLI state                              | pass-through only | survey (`09-hooks.md`)                                                                     |

Findings: no sandbox, checkpointing, LSP, formatter, output style or profile
settings. ZCode has no model flag; the model comes from
`provider_config.json`, which the launcher owns.

## MiniMax Code

Session-private target: `$MINIMAX_DATA_DIR/config.yaml` of the session home
(YAML), and `tui/tui-settings.json`. `mcode exec --config <path>` takes a
per-run file of undocumented format. Every value is checked only after login,
so nothing was measured; rows marked "bundle" come from the 0.7.6 npm bundle
or its changelog.

| Concept               | Native key / file                                                                        | What it does                              | Type                                              | Status            | Source                                                             |
| --------------------- | ---------------------------------------------------------------------------------------- | ----------------------------------------- | ------------------------------------------------- | ----------------- | ------------------------------------------------------------------ |
| Sandbox               | `sandbox.enabled`, `sandbox.filesystem.policy.mode`, `sandbox.network.policy.mode`, …    | Tool sandbox                              | object                                            | pass-through only | bundle                                                             |
| Native delete         | `permission.nativeDelete`                                                                | `rm` deletes instead of moving to Trash   | bool                                              | pass-through only | bundle `CHANGELOG.md`                                              |
| Smart permission mode | `permissionMode: auto`; `--permission smart`                                             | Risk-classifying approvals                | enum                                              | studied           | <https://code.minimax.io/docs/cli/security.md>                     |
| Model source, variant | `minimaxModelSource`, `defaultModelVariant`; `defaultLightModel`, `custom_provider.<id>` | Credential source and model variant       | `token_plan` \| `minimax_api_key`; string; object | studied           | <https://code.minimax.io/docs/cli/configuration.md>                |
| Prompt mode           | `--prompt-mode`                                                                          | Selects the system-instruction set        | `tui` \| `coding` \| `work`                       | studied           | <https://code.minimax.io/docs/cli/automation.md>                   |
| Run bounds            | `--max-steps`, `--timeout`                                                               | Step and time caps (exec)                 | int; duration                                     | studied           | <https://code.minimax.io/docs/cli/automation.md>                   |
| Client mode           | `tuiMode` in `tui/tui-settings.json`; `--tui-mode`                                       | Render mode                               | `regular` \| `fullscreen`                         | studied           | <https://code.minimax.io/docs/cli/reference.md>                    |
| Subagent concurrency  | `subagent.maxConcurrentPerSession`                                                       | Per-session subagent cap                  | int                                               | pass-through only | bundle `CHANGELOG.md`                                              |
| Tool-result size      | `toolResultCompaction.{maxInlineKiB,mcpDetailsMaxInlineKiB}`                             | Inline size before offloading tool output | int                                               | pass-through only | bundle                                                             |
| Runaway guard         | `runawayGuard.enabled`                                                                   | Stops runaway loops                       | bool                                              | pass-through only | bundle                                                             |
| Data contribution     | `dataContribution.enabled`                                                               | Uploads session data for training         | bool, vendor default on                           | studied           | `crates/ah-agents/src/minimax_code.rs`; bundle                     |
| Feature switches      | `agents.default.features.*`, `askUser.enabled`, `skillEvolve.enabled`, `beta.*`          | Capability toggles                        | bool                                              | pass-through only | bundle                                                             |
| Windows safety checks | `skipWindowsHardSafetyChecks`                                                            | Opts out of command and path checks       | bool                                              | pass-through only | bundle `CHANGELOG.md`                                              |
| Self-update           | `mcode update`, `/update`                                                                | No documented off switch                  | none                                              | pass-through only | <https://code.minimax.io/docs/cli/features.md>                     |
| Rewind with files     | `/rewind` "Conversation and files"                                                       | Restores the agent's own edits            | none                                              | pass-through only | [MiniMax-Code.md](../../../specs/3rd-Party-Agents/MiniMax-Code.md) |

Findings: [MiniMax-Code.md](../../../specs/3rd-Party-Agents/MiniMax-Code.md)
says the launcher passes `MAVIS_REGION`; no code sets it. The survey's
`--mode standard|lightweight` is not in the online reference.

## Kimi Code

No Agent Harbor launcher or spec. Session-private target:
`$KIMI_CODE_HOME/config.toml` and `tui.toml` (TOML); `KIMI_CODE_HOME` moves
configuration, sessions and login together. `kimi doctor config [path]`
validates a file.

| Concept                 | Native key / file                                                                                 | What it does                                | Type                                   | Status            | Source                                                                    |
| ----------------------- | ------------------------------------------------------------------------------------------------- | ------------------------------------------- | -------------------------------------- | ----------------- | ------------------------------------------------------------------------- |
| Workspace trust         | `[workspace] require_trust`; `KIMI_CODE_TRUST_WORKSPACE`                                          | Project files load only after trust         | bool, default `true`                   | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Dangerous-command guard | `[permission] dangerous_command_guard`                                                            | Extra confirmation for destructive commands | bool, default `true`                   | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Default plan mode       | `default_plan_mode`; `--plan`                                                                     | Sessions start in plan mode                 | bool                                   | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Loop control            | `[loop_control] max_steps_per_turn, max_attempts_per_step, reserved_context_size`                 | Step and retry caps; the compaction reserve | int                                    | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Background tasks        | `[task] bash_task_timeout_s`; `keep_alive_on_exit`, `print_background_mode`, …                    | Shell timeout and background behaviour      | int; table                             | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Subagent timeouts       | `[subagent] timeout_ms`, `[swarm] timeout_ms`                                                     | Subagent wall-clock limits                  | int                                    | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Secondary model         | `[secondary_model] default_model, models, default_effort`                                         | Model pool for subagents                    | table                                  | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Thinking keep           | `[thinking] keep`                                                                                 | Preserved-thinking policy                   | string                                 | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Tool enable and disable | `[tools] enabled, disabled`                                                                       | Global tool list                            | string arrays                          | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Read and image limits   | `[read] max_chars`, `[image] max_edge_px`, …                                                      | Tool output limits                          | int                                    | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Execution environments  | `[environments]`                                                                                  | Run tools on remote or container hosts      | table                                  | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Updates                 | `update_channel`; `tui.toml [upgrade] auto_install`; `KIMI_CODE_NO_AUTO_UPDATE`                   | Update channel and auto-install             | `latest` \| `canary` \| `stable`; bool | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/env-vars.md>     |
| Behaviour toggles       | `auto_session_title`, `disable_feedback_survey`, `merge_all_available_skills`                     | Session titles, survey, skill merging       | bool                                   | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Client                  | `tui.toml` `tui_mode`, `[editor] command`; `copy_on_select`, `follow_up_behavior`, `[transcript]` | Render mode, external editor                | enum; string                           | studied           | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| MCP timeouts            | `[mcp] startup_timeout_ms, tool_timeout_ms`                                                       | MCP client timing                           | int                                    | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |
| Identity, experimental  | `[identity] name, slug`; `[experimental.cli]`                                                     | Agent name; beta flags                      | table                                  | pass-through only | <https://moonshotai.github.io/kimi-code/en/configuration/config-files.md> |

Findings: `/undo` drops prompts and plan state but does not revert code
(<https://moonshotai.github.io/kimi-code/en/reference/slash-commands.md>).
Provider keys are read only from `[providers.<name>.env]`, not the shell
environment, which a future launcher has to handle.

## Counts

| Agent           | Studied | Pass-through only |
| --------------- | ------- | ----------------- |
| Claude Code     | 17      | 6                 |
| Codex CLI       | 13      | 10                |
| Gemini CLI      | 11      | 7                 |
| Qwen Code       | 12      | 7                 |
| Copilot CLI     | 11      | 7                 |
| Cursor CLI      | 7       | 9                 |
| OpenCode        | 8       | 12                |
| Amp             | 5       | 10                |
| Goose           | 7       | 10                |
| Crush           | 6       | 9                 |
| Antigravity CLI | 8       | 10                |
| Grok Build      | 16      | 6                 |
| Muse            | 7       | 8                 |
| ZCode           | 4       | 9                 |
| MiniMax Code    | 6       | 9                 |
| Kimi Code       | 9       | 7                 |
| Total           | 147     | 136               |
