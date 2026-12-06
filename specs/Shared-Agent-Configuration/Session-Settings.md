---
title: Shared Agent Configuration — Session Settings
status: proposed
last_updated: 2026-12-06
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode geminiignore qwenignore cursorignore crushignore xhigh -->

# Session settings

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3.

Settings that shape a whole session rather than adding a named item. They are
ordinary preferences unless marked security-critical. Every key here also has
a per-agent form, `agent-config.agents.<agent>.<key>`, that configures only
that agent ([README § Per-agent forms](README.md#per-agent-forms-and-precedence)).

The "native forms" lists on this page are a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of the
Agent Capability Model, which is the authoritative per-version record; each
list names the date and how it was established. Concepts promoted from the
agent-specific survey (SAC-AREQ4) are documentation facts of 2026-12-04, not
measured, and `unverified` until measured.

## Model and reasoning effort

| Key                                           | Type                                            | Meaning                                                                                                                                 |
| --------------------------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.effort`                         | `low` \| `medium` \| `high` \| `xhigh` \| `max` | Reasoning effort for every agent that has a setting for it.                                                                             |
| `agent-config.agents.<agent>.model`           | string                                          | Default model for that agent when the launch names none (a `default-agents` entry's `model` or `--model` wins).                         |
| `agent-config.agents.<agent>.effort`          | effort level                                    | Overrides `agent-config.effort` for that agent.                                                                                         |
| `agent-config.model-tiers.<tier>.<agent>`     | string                                          | What the tiers `fast`, `balanced`, `strongest` (used by commands and subagents) mean for each agent. Defaults ship in `ah-lib` (below). |
| `agent-config.agents.<agent>.fallback-models` | array of up to 3 model names                    | Tried in order when the model is overloaded. Model names are the agent's, so this key has only the per-agent form.                      |
| `agent-config.agents.<agent>.secondary-model` | string                                          | The smaller model the agent uses for side tasks (titles, summaries, subagents). Per-agent form only.                                    |

`agent-config.agents.<agent>.effort` is the per-agent form of
`agent-config.effort`; `model`, `fallback-models` and `secondary-model` have
no shared form, because their values are model names of one agent.

**Model tiers.** A command's or a subagent's `model` that names a tier
resolves through `agent-config.model-tiers.<tier>.<agent>` (any `--agent`
spelling of the agent), with one resolver for both; a tier with no model for
the agent is a `partial` loss and the item runs on the session's model. The
defaults ship in `ah-lib://agent-config/model-tiers.toml`, which may set
`agent-config.model-tiers` and nothing else, merged as the built-in defaults
layer ([Configuration.md](../Configuration.md#configuration-layers-and-precedence),
layer 14), so every configured value overrides them. They name only models
grounded in the agent's documentation or installed source, each cited in the
file: Claude Code `haiku`, `sonnet`, `opus` and Gemini CLI
`gemini-3.1-flash-lite`, `gemini-3.5-flash`, `gemini-2.5-pro` (0.68.0's
flash-lite, flash and default models). Codex (no published tier order of its
model presets), OpenCode (a model names a provider, which is the user's
choice) and the agents whose subagent `model` is not measured have none. The
launch report lists every configured `model-tiers` value, and a shipped one
only when an item of the launch used it.

Fallback models (documentation, 2026-12-04): Claude Code `fallbackModel`,
Qwen `modelFallbacks` (comma-joined); `unverified` Gemini
`modelConfigs.modelChains`; `unsupported` elsewhere. Secondary model: Qwen
`fastModel`, Kimi `[secondary_model] default_model`, OpenCode `small_model`
(V2 `agents.title.model`), Crush `models.small`; `unverified` MiniMax
`defaultLightModel`; `unsupported` elsewhere.

`<agent>` is an `--agent` spelling. Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md#reasoning-effort));
each level maps to the same name unless noted:

- Claude Code: `--effort` (or `CLAUDE_CODE_EFFORT_LEVEL`). The `effortLevel`
  setting stops at `xhigh` and silently drops `max`, so effort is delivered
  as the flag.
- Codex: `model_reasoning_effort` (its `ultra` tier is not reachable).
- Copilot: `--reasoning-effort` (`--effort` is an undocumented alias).
- Grok: `--reasoning-effort` or `[models] default_reasoning_effort`.
- Muse: `--reasoning-effort` or the `reasoning_effort` setting (its gated
  `ultra` tier is not reachable). Agent Harbor passes
  `-c reasoning_effort="<level>"`, which every Muse launch mode (TUI, `exec`,
  `serve`) takes.
- Antigravity: `--effort` (no settings key).
- Kimi: `[thinking] effort`.
- OpenCode: `--variant` (`opencode run` only), or `agent.<name>.variant`.
  Agent Harbor writes `agent.build.variant` (the default agent) in the
  session's OpenCode configuration file.
- Cursor: the `effort=` model parameter (`--model 'id[effort=high]'`); its
  values come from the server per model, so it is `unverified`.
- MiniMax: `defaultModelThinking.effort`; `unverified` (checked only after
  login).
- `partial`:
  - Crush: `--reasoning-effort` accepts `low`…`high`, for OpenAI models only;
    the level is clamped, and Anthropic models get only `think`.
  - Amp: `--mode` `low`, `medium`, `high`, with `xhigh` and `max` → `ultra`;
    a mode also chooses the model, system prompt and tools.
- `unsupported`: Gemini (only a raw `thinkingConfig` model override), Qwen,
  Goose.

Where an agent accepts only the levels the selected model advertises (Codex,
Copilot, Grok, Kimi, OpenCode), a level the model lacks is clamped to the
nearest lower level it has, and the launch report shows the result as
`partial(effort <asked> → <delivered>)`. A level the agent itself lacks is
clamped the same way. The selected model is the
launch's own (`--model`, a `default-agents` entry's `model`), else
`agents.<agent>.model`. The model's levels come from the configuration facet,
which records Codex 0.167.1's built-in catalog (`gpt-5.5` stops at `xhigh`;
`gpt-5.6-luna`, `gpt-6-luna` and `codex-auto-review` stop at `max`; the
others reach `ultra`, which no shared level asks for). For a model whose
levels are not recorded, or when no model is named, the level is passed as
asked and the report says the agent decides.

`agents.<agent>.effort` replaces `effort` for that agent, and the report shows
the shared value `ignored` ("overridden by …"); a per-agent value for another
agent is `ignored` ("for <agent> only"). `agents.<agent>.model` is passed as
the launcher's own model option when the launch names no model, and is
`ignored` when it names one; Amp has no model option (its mode chooses the
model), so it is `unsupported` there.

## Session environment

`agent-config.env` is a table of variable names to strings, set in the agent
process's environment. **Security-critical** (a variable such as an API base
URL or a preload path changes where the agent sends data or what it runs).
Secrets do not belong here: a credential is an Extension `[[credentials]]`
entry injected from the vault. A name is `[A-Za-z_][A-Za-z0-9_]*`; layers merge
per variable, and each variable a repository or workspace layer sets needs
consent ([README § Security](README.md#security)). A name that a launcher sets itself (the proxy
and credential variables) is refused with an error naming the launcher.

The refused names are listed once, in `ah_config_types::agent_config::launcher_env`,
each with the launcher that sets it: the LLM proxy endpoints and every
credential variable a launcher writes (`ANTHROPIC_BASE_URL`,
`ANTHROPIC_API_KEY`, `OPENAI_BASE_URL`, `GEMINI_API_KEY`, …, a superset of the
launchers' credential table), each agent's home and configuration variables
(`CODEX_HOME`, `GROK_HOME`, `COPILOT_HOME`, `HOME`, the `XDG_*` directories),
the network proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
`NO_PROXY`, in both cases), the variables session-settings delivery itself
sets (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`, `OPENCODE_CONFIG`,
`OPENCODE_TUI_CONFIG`), and every `AH_`/`_AH_` variable. Names are compared
ignoring ASCII case, because Windows environment names are case-insensitive
(`anthropic_base_url` is `ANTHROPIC_BASE_URL` there). The refusal is a
validation fault of the layer, so the layer's `[agent-config]` section is
dropped and the launch report names the variable and the launcher. The
session-settings emitter refuses such a name again (`unsupported`, naming the
launcher), so a resolution that did not pass validation still cannot set it.

## Context exclusion

| Key                                      | Type                               | Meaning                                                    |
| ---------------------------------------- | ---------------------------------- | ---------------------------------------------------------- |
| `agent-config.context.ignore`            | array of gitignore-syntax patterns | Files the agent must not read or index. Union over layers. |
| `agent-config.context.respect-gitignore` | bool                               | Whether the agent skips git-ignored files when searching.  |

`ignore` is delivered in one of three ways:

- **A session-private ignore file**, where the agent reads one from a
  configurable path: Gemini `context.fileFiltering.customIgnoreFilePaths`
  (the file holds the patterns verbatim and is listed in the session's Gemini
  system settings), Qwen `customIgnoreFiles`.
- **`deny` `read(...)` permission rules**, where the agent has them: Claude
  Code `permissions.deny` `Read(...)`, Grok `--deny Read(...)`, OpenCode
  `permission.read` (`{"<glob>": "deny"}`), and Amp `amp.permissions` with
  `action: "reject"` (Amp matches the absolute path its Read tool is given,
  so an anchored pattern becomes `<workspace>/<pattern>`; measured
  2026-12-05 with `amp permissions test`). Antigravity accepts a `permissions.deny` key but checks
  the rule text only after login, and no path-scoped read rule of Copilot
  1.0.105 was observed accepted, so both are `unverified`. A pattern becomes
  a rule's glob as follows: a leading `/` anchors it at the workspace root
  (`./…` in a `Read(...)` rule, the bare path in a glob), a trailing `/` covers
  the directory's contents (`…/**`), an unanchored single-segment pattern is
  `**/<pattern>` in OpenCode's and Amp's globs, and a negated pattern (`!…`)
  has no deny form and is reported `unsupported`.
- **A project-root ignore file by delivery rule 3**: `.cursorignore`, which
  the Cursor CLI and GUI both read, and `.crushignore` for Crush. Crush has no
  path-scoped deny rule.

Agents with none of these report it `unsupported`: Codex, Kimi, Muse, MiniMax,
Goose and ZCode. It is a hint that keeps content out of the model's context,
not a confinement; confinement is the sandbox's `blacklist-paths`.

`respect-gitignore` (measured 2026-12-04): Gemini
`context.fileFiltering.respectGitIgnore`; Grok `[tools] respect_gitignore`;
`partial(file picker only)` Claude Code and Copilot `respectGitignore`;
`partial` Cursor CLI, which always reads `.gitignore` (`true` holds with no
setting, `false` has no form). Other agents have no record and report it
`unverified`.

## Agent behaviour switches

| Key                               | Type                      | Meaning                                                                                         |
| --------------------------------- | ------------------------- | ----------------------------------------------------------------------------------------------- |
| `agent-config.telemetry`          | bool                      | `false` turns off the agent's usage telemetry sent to its vendor.                               |
| `agent-config.auto-memory`        | bool                      | Whether the agent keeps its own memory between sessions.                                        |
| `agent-config.commit-attribution` | `agent-default` \| `none` | Whether the agent adds itself to commits it makes (co-author trailers, "Generated with" lines). |

Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md));
Qwen, Goose and ZCode entries are documentation facts, not measured:

- **`telemetry = false`**:
  - Supported:
    - Claude Code: env `DISABLE_TELEMETRY=1`.
    - Codex: `analytics.enabled = false`.
    - Gemini: `privacy.usageStatisticsEnabled = false`. `telemetry.enabled`
      only exports OpenTelemetry to the user's own collector and is left
      alone.
    - Crush: `options.disable_metrics = true`, or env `CRUSH_DISABLE_METRICS`.
    - Grok: `[features] telemetry = "off"`, or env
      `GROK_TELEMETRY_ENABLED=false`, which Agent Harbor sets.
    - Kimi: `telemetry = false`, or env `KIMI_DISABLE_TELEMETRY`.
    - Muse: `telemetry.enabled = false`.
    - Qwen: `telemetry`.
  - `partial(client-side only)`: Copilot, through the launch flag
    `--disable-client-telemetry`; it has no settings key.
  - `unverified`:
    - MiniMax: only `dataContribution.enabled` and
      `MCODE_DISABLE_EVAL_CAPTURE` exist.
    - Antigravity: `/config` has the switch, but its settings key is unknown.
  - `unsupported`: Cursor (privacy mode is an account setting), OpenCode,
    Amp.
- **`auto-memory = false`**:
  - Supported:
    - Claude Code: `autoMemoryEnabled: false`.
    - Codex: `features.memories = false`.
    - Gemini: `experimental.autoMemory = false`.
    - Copilot: `memory: false`.
    - Grok: `[memory] enabled = false`, or env `GROK_MEMORY=0` (`1` for
      `true`), which Agent Harbor sets.
    - Qwen: `memory.enableManagedAutoMemory`.
    - ZCode: `features.memory`.
  - `unverified`: MiniMax `memory.enabled` and `beta.autoMemory`.
  - `unsupported`: Kimi, Muse (it has memory tools but no switch),
    Antigravity, Cursor, OpenCode, Amp, Crush.
- **`commit-attribution = none`**:
  - Supported:
    - Claude Code: `attribution: {commit: "", pr: ""}`. The older
      `includeCoAuthoredBy` is deprecated.
    - Copilot: `includeCoAuthoredBy: false`.
    - Cursor: `attribution.attributeCommitsToAgent` and
      `attribution.attributePRsToAgent` set to `false`.
    - Amp: `amp.git.commit.coauthor.enabled` and
      `amp.git.commit.ampThread.enabled` set to `false`, or env
      `AMP_DISABLE_AMP_COAUTHOR_TRAILER=1` and
      `AMP_DISABLE_AMP_THREAD_TRAILER=1`, which Agent Harbor sets.
    - Crush: `options.attribution.trailer_style = "none"` and
      `generated_with = false`.
  - `unsupported(account-controlled)`: Codex. It adds a co-author trailer
    under the ChatGPT workspace's `commit_attribution_enabled` claim and has
    no local switch.
  - No attribution to remove: Gemini, OpenCode, Grok, Kimi, Muse, MiniMax and
    Antigravity add none, so `none` is reported `delivered` with no setting
    written.
  - Others: `unverified`.

## Session behaviour

Promoted from the agent-specific survey: each concept below is found in two or
more agents.

| Key                                      | Type                                                                                                   | Meaning                                                                                                                 |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------- |
| `agent-config.checkpointing`             | bool                                                                                                   | The agent's own file checkpoints behind its undo or rewind command. Agent Harbor's time travel does not depend on them. |
| `agent-config.compaction.auto`           | bool                                                                                                   | Automatic compaction of the conversation.                                                                               |
| `agent-config.compaction.threshold`      | number, 0–1                                                                                            | Share of the context window at which the agent compacts.                                                                |
| `agent-config.context-window`            | integer                                                                                                | Context size the agent assumes for a model it does not know.                                                            |
| `agent-config.max-turns`                 | integer                                                                                                | Model steps the agent takes for one user message before it stops.                                                       |
| `agent-config.headless-timeout`          | duration (`"30m"`)                                                                                     | Wall-clock limit of a non-interactive run.                                                                              |
| `agent-config.session-retention-days`    | integer ≥ 1                                                                                            | Days the agent keeps its own saved sessions.                                                                            |
| `agent-config.prompt-history`            | bool                                                                                                   | Whether the agent keeps the user's prompt history between sessions.                                                     |
| `agent-config.session-titles`            | bool                                                                                                   | Whether the agent titles sessions with a model call.                                                                    |
| `agent-config.ask-user`                  | bool                                                                                                   | Whether the agent may stop to ask the user a question. Whether Agent Harbor answers one is `manager.auto-answer`.       |
| `agent-config.output-style`              | string                                                                                                 | The agent's response style by name: `default`, `explanatory`, `learning`, or one defined below.                         |
| `agent-config.output-styles.<name>`      | table: `description`, `prompt` / `prompt-file`, `keep-coding-instructions` (bool), `agents`, `enabled` | A custom output style. Named-item rules.                                                                                |
| `agent-config.context.read-other-agents` | bool                                                                                                   | Whether the agent reads other agents' instruction, rule and skill files (`.claude/`, `~/.codex/`).                      |

Native forms (documentation and source, 2026-12-04):

- **`checkpointing`**: Claude Code `fileCheckpointingEnabled` (the launcher's
  seeded `tengu_use_file_checkpoints` gate follows it); Gemini and Qwen
  `general.checkpointing.enabled`; OpenCode `snapshots` (V1 `snapshot`);
  `unverified` Cursor `rewind`. MiniMax restores files on `/rewind` with no
  switch: `true` is delivered with no setting, `false` is `unsupported`.
  `unsupported`: Codex, Copilot, Amp, Goose, Crush, Antigravity, ZCode, and
  Grok, Kimi and Muse, whose rewinds restore the conversation only.
- **`compaction.auto`**: Claude Code `autoCompactEnabled`; OpenCode
  `compaction.auto`; Crush `option auto-summarize`; Goose
  `GOOSE_AUTO_COMPACT_THRESHOLD = 0` for `false`. `unsupported` elsewhere.
- **`compaction.threshold`**: Gemini `model.compressionThreshold`; Qwen
  `context.autoCompactThreshold`; Goose `GOOSE_AUTO_COMPACT_THRESHOLD`; Grok
  `[session] auto_compact_threshold_percent` (×100). `partial(tokens for the
launch's model)`: Claude Code `autoCompactWindow`, Codex
  `model_auto_compact_token_limit` and Kimi `[loop_control]
reserved_context_size`, computed from the context window of the launch's
  model, and `unsupported` when the launcher does not know it. `unverified`:
  Muse `context_compaction.soft_threshold`. `unsupported` elsewhere.
- **`context-window`**: Codex `model_context_window`; Goose
  `GOOSE_CONTEXT_LIMIT`; `unverified` Qwen
  `model.generationConfig.contextWindowSize`.
- **`max-turns`**: Goose `GOOSE_MAX_TURNS`; Kimi `[loop_control]
max_steps_per_turn`; Grok `--max-turns` (non-interactive); MiniMax
  `--max-steps` and Muse `--max-model-steps` (non-interactive only,
  `partial` interactively). `partial(per session)`: Gemini and Qwen
  `model.maxSessionTurns`, which caps the whole session.
- **`headless-timeout`**: MiniMax `mcode exec --timeout`; Antigravity
  `--print-timeout`.
- **`session-retention-days`**: Claude Code `cleanupPeriodDays`; Qwen
  `general.cleanupPeriodDays`; Gemini `general.sessionRetention.maxAge =
"<n>d"`; Grok `[storage] cleanup_ttl_days`; `unverified` Muse
  `session_retention_days`.
- **`prompt-history`**: Codex `history.persistence` (`save-all` \| `none`);
  Antigravity `historySize = 0` for `false`.
- **`session-titles`**: Goose `GOOSE_DISABLE_SESSION_NAMING` (inverted); Kimi
  `auto_session_title`.
- **`ask-user`**: Copilot `askUser`; `unverified` MiniMax `askUser.enabled`;
  `false` by removing the question tool where it is a tool (Claude Code
  `AskUserQuestion`, ZCode `AskUserQuestion`, as `disabled-tools` does).
- **`output-style`**: Claude Code `outputStyle`, with custom styles as
  `output-styles/<name>.md` in the session home's `.claude/`; Qwen
  `general.outputStyle` (built-ins `Concise`, `Proactive`, `Explanatory`,
  `Learning`; custom styles `unverified`). A built-in name one agent lacks is
  `unsupported` for it. `unsupported` elsewhere (Codex `personality` is
  deprecated).
- **`context.read-other-agents`**: Muse
  `context.foreign_personal_rules` and `foreign_personal_skills`; OpenCode
  `OPENCODE_DISABLE_CLAUDE_CODE`; `partial(skills only)` Amp
  `amp.skills.disableClaudeCodeSkills`. `unsupported` for the agents that read
  `.claude/` unconditionally (Copilot, Qwen, Grok, Cursor, Goose, MiniMax).

## Tools and shell

| Key                                                                   | Type                                                                          | Meaning                                                                                                                          |
| --------------------------------------------------------------------- | ----------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.disabled-tools`                                         | array of neutral tool names                                                   | Tools removed from the agent, never offered to the model; a `deny` rule instead refuses a call.                                  |
| `agent-config.subagent-delegation`                                    | bool                                                                          | Whether the agent may spawn subagents, its built-in ones and `agent-config.subagents`.                                           |
| `agent-config.web-search`, `.web-fetch`                               | bool                                                                          | The agent's web tools.                                                                                                           |
| `agent-config.shell` (security-critical)                              | string                                                                        | The shell the agent's shell tool runs.                                                                                           |
| `agent-config.shell-timeout-secs`                                     | integer                                                                       | Default timeout of one shell tool call.                                                                                          |
| `agent-config.tool-environment` (security-critical)                   | table: `inherit` (`all` \| `core` \| `none`), `exclude` (array of name globs) | The environment of the agent's tool subprocesses (`agent-config.env` is the agent's own).                                        |
| `agent-config.additional-directories` (security-critical)             | array of paths                                                                | Directories outside the workspace the agent may read and edit.                                                                   |
| `agent-config.dangerous-command-guard` (security-critical, monotonic) | bool                                                                          | Extra confirmation before destructive shell commands, even in an unattended mode. `false` needs consent from a repository layer. |

The agent's own sandbox is [Agent-Sandbox.md](Agent-Sandbox.md); language
servers are [LSP.md](LSP.md).

Native forms (documentation and source, 2026-12-04):

- **`disabled-tools`**: Claude Code `--disallowedTools`; Copilot
  `--excluded-tools`; Grok `--disallowed-tools`; Amp `amp.tools.disable`;
  ZCode `--disallowed-tools` (joined with the launcher's list); Kimi `[tools]
disabled`. Elsewhere `partial(offered, refused)`: a bare `deny` rule for the
  tool ([Permissions.md](Permissions.md)), or `unsupported` where the agent has
  none.
- **`subagent-delegation`**: Grok `[subagents] enabled` (headless launches keep
  `--no-subagents` unless `true`); ZCode `features.subagent`; Crush `option
subagents`; elsewhere `false` is `disabled-tools = ["subagent"]`.
- **`web-search`, `web-fetch`**: Codex `web_search` (`live` \| `disabled`; the
  launcher's `--search` follows it), fetch `unsupported`; Grok
  `disable_web_search` (inverted) and `[features] web_fetch`; `unverified`
  Muse `tools.web_search`, `tools.web_fetch.enabled` and MiniMax
  `agents.default.features.webSearch`. Elsewhere `false` is
  `disabled-tools`, and `true` holds without a setting where the tool exists.
- **`shell`**: OpenCode `shell`; Goose `GOOSE_SHELL`; `partial` Claude Code
  `defaultShell` (`bash` \| `powershell` only, for `!` commands).
- **`shell-timeout-secs`**: Grok `[toolset.bash] timeout_secs`; Kimi `[task]
bash_task_timeout_s`; `unverified` Qwen `tools.shell.defaultTimeoutMs`.
- **`tool-environment`**: Codex `shell_environment_policy.{inherit,exclude}`;
  `unverified` Grok `[shell_environment_policy]`; `partial(exclude only)`
  Gemini and Qwen `advanced.excludedEnvVars`.
- **`additional-directories`**: Claude Code
  `permissions.additionalDirectories`; Gemini and Qwen
  `context.includeDirectories`; Copilot and Antigravity `--add-dir`, repeated.
  `unsupported` elsewhere.
- **`dangerous-command-guard`**: Kimi `[permission] dangerous_command_guard`;
  Crush's built-in list holds `true` with no setting, `false` is
  `unsupported` (its list is edited by `agents.crush.dangerous-commands`);
  `unverified` Goose `SECURITY_PROMPT_ENABLED`.

## Terminal presentation

User scope only (a repository cannot set them; they are reported
`ignored: not a user layer` when it tries). The layers read are the user's own:
the user file, the account's managed file, and the invoking user's environment,
`--config` and flags; the system, organisation, team, workspace and repository
layers are not.

| Key                                  | Type                        | Meaning                                                                                                                                                   |
| ------------------------------------ | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.ui.theme`              | `auto` \| `dark` \| `light` | The agent's terminal colour theme, mapped to the agent's nearest theme.                                                                                   |
| `agent-config.ui.notifications`      | bool                        | Whether the agent rings the terminal or posts desktop notifications. Agent Harbor's own [notification routing](../Notification-Routing.md) is unaffected. |
| `agent-config.ui.status-line`        | argv array                  | A command whose output the agent shows as its status line.                                                                                                |
| `agent-config.ui.vim-mode`           | bool                        | Vim editing in the agent's prompt.                                                                                                                        |
| `agent-config.ui.editor`             | argv array                  | The external editor the agent opens for a long prompt or a diff.                                                                                          |
| `agent-config.ui.screen`             | `inline` \| `fullscreen`    | Whether the agent draws on the alternate screen.                                                                                                          |
| `agent-config.ui.show-thinking`      | bool                        | Show the model's reasoning or its summaries in the transcript.                                                                                            |
| `agent-config.ui.transcript-detail`  | `low` \| `medium` \| `high` | How much of each tool call the transcript shows.                                                                                                          |
| `agent-config.ui.show-costs`         | bool                        | Show the session's cost.                                                                                                                                  |
| `agent-config.ui.tips`               | bool                        | Tips and hints while the agent works.                                                                                                                     |
| `agent-config.agents.<agent>.keymap` | table                       | Key bindings in the agent's own action names; per-agent form only.                                                                                        |

Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md#secondary-model-default-context-exclusion-terminal-presentation)):

- **Theme**:
  - Claude Code: `theme` (`auto`, `dark`, `light`).
  - Gemini: `ui.theme` `Default` (dark) or `Default Light`, with
    `ui.autoThemeSwitching` `true` for `auto` and `false` otherwise
    (measured 2026-12-05 in the 0.68.0 source).
  - Grok: `[ui] theme`, or env `GROK_THEME` (`auto`, `dark`, `light`), which
    Agent Harbor sets (measured 2026-12-05).
  - Muse: `tui.terminal_background` (`auto`, `dark`, `light`; measured
    2026-12-05 with `muse exec --provider echo -c`).
  - Kimi: `theme` in `tui.toml`.
  - `partial`:
    - Copilot `theme`, which has no `dark` or `light` value (`auto` →
      `default`).
    - OpenCode `theme` in `tui.json`: only `auto` has a form (the `system`
      theme); its other themes are named, with no generic dark or light one.
  - `unverified`:
    - Codex `tui.theme` names a syntax-highlighting theme and accepts any
      string, so which names stand for dark, light or auto is not
      established.
    - MiniMax: only theme ids `<name>/light` and `<name>/dark` are in the
      bundle, and values are checked after login.
  - `unsupported`: Cursor, Crush, Antigravity, Amp.
- **Notifications**:
  - Claude Code: `preferredNotifChannel`, `notifications_disabled` for
    `false` and `auto` for `true` (in the 2.1.322 settings schema, measured
    2026-12-05).
  - Codex: `tui.notifications`.
  - Gemini: `general.enableNotifications`.
  - Copilot: `notifications` and `beep`.
  - Cursor: `notifications`.
  - Crush: `options.notifications = "disabled"`.
  - Antigravity: `notifications`.
  - Amp: `--notifications` and `--no-notifications`.
  - Kimi: `[notifications] enabled` in `tui.toml`.
  - OpenCode: `attention.notifications` in `tui.json`.
  - `unverified`: Grok `[ui.notifications] method`, MiniMax
    `tui.notifications`.
  - `partial`: Muse, which has no off switch (`true` holds with no setting,
    `false` has no form).
- **Status line**:
  - Claude Code, Copilot and Cursor: `statusLine {type: "command", command}`.
  - Grok: `[ui.status_line] type = "command"`, `command`.
  - Kimi: `[status_line] command` in `tui.toml`.
  - Qwen: `ui.statusLine`, not measured.
  - `unverified`: Antigravity `statusLine`, MiniMax
    `tui.customStatusLine.command`.
  - `unsupported`:
    - Codex: `tui.status_line` lists built-in items only.
    - Gemini, OpenCode, Crush, Muse.

Promoted presentation keys (documentation and source, 2026-12-04):

- **`vim-mode`**: Claude Code and Copilot `editorMode = "vim"`; Codex
  `tui.vim_mode_default`; Gemini and Qwen `general.vimMode`; Cursor
  `editor.vimMode`; Amp `amp.terminal.vimMode`; Antigravity `editorMode`;
  `unverified` Muse `tui.editor_mode`; `partial(navigation only)` Grok `[keys]
vim = "nav"`.
- **`editor`**: Kimi `[editor] command` in `tui.toml`; Antigravity `editor`;
  Goose `GOOSE_PROMPT_EDITOR`; `partial(named editors only)` Gemini and Qwen
  `general.preferredEditor`.
- **`screen`**: Claude Code `tui` (`default` \| `fullscreen`); Grok `[ui]
screen_mode`; MiniMax `tuiMode`; Kimi `tui_mode`; Antigravity
  `altScreenMode`. `fullscreen` is `ignored (launcher-owned)` for Codex and
  Grok, whose launchers keep the recorded session inline (`--no-alt-screen`).
- **`show-thinking`**: Claude Code `showThinkingSummaries`; Codex
  `hide_agent_reasoning` (inverted); Cursor `display.showThinkingBlocks`; Grok
  `[ui] show_thinking_blocks`; Goose `GOOSE_CLI_SHOW_THINKING`; Muse
  `tui.reasoning_summaries`; `unverified` Kimi `[transcript] thinking`.
- **`transcript-detail`**: Antigravity `verbosity`; Muse `tui.verbose_output`
  (`less` \| `edits` \| `more`); `partial` Claude Code `verbose` (`high` only).
- **`show-costs`**: Amp `amp.showCosts`; Goose `GOOSE_CLI_SHOW_COST`.
- **`tips`**: Claude Code `spinnerTipsEnabled`; Antigravity `showTips`; Cursor
  `hints`; Gemini and Qwen `ui.hideTips` (inverted; the launchers hide them
  when the key is absent).
- **`keymap`**: Codex `tui.keymap`; OpenCode `keybinds` (V2 `cli.json`, V1
  `tui.json`); Amp `amp.keymap`; Antigravity `keybindings.json`; Claude Code
  `keybindings.json` in the session home's `.claude/`.

OpenCode and Kimi keep these keys in a TUI file separate from their main
configuration. The launcher writes that file too.

## Delivery of session settings

**The launch mode never changes a setting's value.** Each key alone decides
its value in every launch mode (interactive, headless, ACP): `auto-memory`
alone decides the agent's memory, `subagent-delegation` alone its subagents,
`telemetry` alone its telemetry, headless or not. A key that is unset leaves
the agent's own default; no launcher sets a value of its own for a launch
mode. Grok Build's headless launches pass neither `--no-memory` nor
`--no-subagents`: `auto-memory` reaches Grok as `GROK_MEMORY` (`0` or `1`)
in every mode, and only `subagent-delegation = false` (SAC-M11) will pass
`--no-subagents`. A launch mode can only limit which form a value can take,
as an ACP stdio launch does below.

Each value goes where the README's delivery rules allow, in this order:

- **Launch arguments and variables** (rule 1): flags (`--effort`,
  `--reasoning-effort`, `--mode`, `--deny`, `--disable-client-telemetry`,
  `--notifications`), configuration overrides (Codex and Muse `-c`), process
  variables (`DISABLE_TELEMETRY`, `GROK_MEMORY`, `GROK_THEME`, the Amp
  trailer switches, `agent-config.env`), and inline settings documents:
  Claude Code's `--settings <json>`, which the Claude launcher merges into
  the one `--settings` it passes (its own keys win; a configured status line
  becomes the one its cache-reporting status line runs), and Antigravity's
  `--settings <json>`.
- **Session-private files named by a variable** (rule 1), in the session
  directory and removed at teardown: Gemini's system settings
  (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`, whose scope overrides the user and
  workspace settings) and the ignore file they list, OpenCode's configuration
  (`OPENCODE_CONFIG`, merged over the global one) and TUI configuration
  (`OPENCODE_TUI_CONFIG`). Such a file is not delivered when the launch
  environment already sets its variable, or, for Gemini, when the host has
  system settings or system defaults of its own, because delivery would
  replace them; the values are then `unsupported` with that reason.
- **A session file named by a flag, over the agent's own** (rule 1): Amp's
  `--settings-file` replaces its default `~/.config/amp/settings.json`, so the
  session file holds that file's contents (read from the agent's home,
  managed or the user's, never written) with the session's values over them;
  a settings file that is not a plain JSON object is not replaced and the
  values are `unsupported`.
- **A project-root file** (rule 3): Cursor CLI's `.cursorignore`.
- **A settings file of the managed home, merged key by key** (rule 2): Copilot
  `~/.copilot/config.json`, Grok `$GROK_HOME/config.toml` and Qwen
  `~/.qwen/settings.json`, which their launchers rewrite at every launch, and
  Cursor CLI `~/.cursor/cli-config.json`, which the agent writes its own state
  to. In an Agent Harbor-managed home (`--home-isolation isolated`) the file
  is Agent Harbor's to merge into. Before the agent starts, delivery records
  each session key's value in the file (or its absence). The session's
  values then reach the file through the launcher's own rewrite (Copilot,
  Grok, Qwen), where they win over the launcher's keys (Copilot's `theme`,
  Qwen's `telemetry.enabled`), or through delivery itself (Cursor CLI).
  At teardown exactly those keys are put back, or removed, and every
  other key stays, whoever wrote it: Copilot's login, the launcher's own
  keys, and the state Cursor CLI wrote during the session. A launcher key
  the session replaced comes back with the next launch's rewrite. In the
  user's own home these files are never written, so the values are
  `unsupported`, with a reason naming the managed home; none of these
  values has a flag or variable form in the measured versions. ZCode's
  settings location was not measured (ZCode is never run), so its values
  stay `unsupported` with that reason. The file must lie inside the managed
  home with no `..` component and no symbolic link on its way; this is checked
  when the merge is planned, again before delivery writes and again before
  teardown writes. The agent runs in that home and could replace the file with
  a link to one outside it, which teardown, running outside the agent's
  sandbox, would otherwise rewrite: teardown then leaves it alone and logs a
  warning.

An **ACP stdio launch** (an `acp_binary` or `acp_stdio_command` launch) runs
the agent's ACP command, whose command line takes fewer flags. The facet
records the flags each agent's ACP command takes (Grok Build's `grok agent`:
`--reasoning-effort`, and no `--deny`; measured 2026-12-05); every other flag,
and every document a flag carries, is reported `unsupported` for that launch
with the reason, while variables and session files are delivered as usual.
An agent with no recorded ACP flags takes none.
