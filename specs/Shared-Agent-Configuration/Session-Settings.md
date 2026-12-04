---
title: Shared Agent Configuration — Session Settings
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode geminiignore qwenignore cursorignore crushignore xhigh -->

# Session settings

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3.

Settings that shape a whole session rather than adding a named item. They are
ordinary preferences unless marked security-critical.

## Model and reasoning effort

| Key                                       | Type                                            | Meaning                                                                                                                         |
| ----------------------------------------- | ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.effort`                     | `low` \| `medium` \| `high` \| `xhigh` \| `max` | Reasoning effort for every agent that has a setting for it.                                                                     |
| `agent-config.agents.<agent>.model`       | string                                          | Default model for that agent when the launch names none (a `default-agents` entry's `model` or `--model` wins).                 |
| `agent-config.agents.<agent>.effort`      | effort level                                    | Overrides `agent-config.effort` for that agent.                                                                                 |
| `agent-config.model-tiers.<tier>.<agent>` | string                                          | What the tiers `fast`, `balanced`, `strongest` (used by commands and subagents) mean for each agent. Defaults ship in `ah-lib`. |

`<agent>` is an `--agent` spelling. Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md#reasoning-effort));
each level maps to the same name unless noted:

- Claude Code: `--effort` (or `CLAUDE_CODE_EFFORT_LEVEL`). The `effortLevel`
  setting stops at `xhigh` and silently drops `max`, so effort is delivered
  as the flag.
- Codex: `model_reasoning_effort` (its `ultra` tier is not reachable).
- Copilot: `--reasoning-effort` (`--effort` is an undocumented alias).
- Grok: `--reasoning-effort` or `[models] default_reasoning_effort`.
- Muse: `--reasoning-effort` (its gated `ultra` tier is not reachable).
- Antigravity: `--effort` (no settings key).
- Kimi: `[thinking] effort`.
- OpenCode: `--variant`, or `agent.<name>.variant`.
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
`partial(effort <asked> → <delivered>)`.

## Session environment

`agent-config.env` is a table of variable names to strings, set in the agent
process's environment. **Security-critical** (a variable such as an API base
URL or a preload path changes where the agent sends data or what it runs).
Secrets do not belong here: a credential is an Extension `[[credentials]]`
entry injected from the vault. A name is `[A-Za-z_][A-Za-z0-9_]*`; layers merge
per variable, and each variable a repository or workspace layer sets needs
consent ([README § Security](README.md#security)). A name that a launcher sets itself (the proxy
and credential variables) is refused with an error naming the launcher.

## Context exclusion

| Key                                      | Type                               | Meaning                                                    |
| ---------------------------------------- | ---------------------------------- | ---------------------------------------------------------- |
| `agent-config.context.ignore`            | array of gitignore-syntax patterns | Files the agent must not read or index. Union over layers. |
| `agent-config.context.respect-gitignore` | bool                               | Whether the agent skips git-ignored files when searching.  |

`ignore` is delivered in one of three ways:

- **A session-private ignore file**, where the agent reads one from a
  configurable path: Gemini `context.fileFiltering.customIgnoreFilePaths`,
  Qwen `customIgnoreFiles`.
- **`deny` `read(...)` permission rules**, where the agent has them: Claude
  Code, Copilot, Cursor, Grok, OpenCode `permission.read`, and Amp
  `amp.permissions` with `action: "reject"`. Antigravity accepts a
  `permissions.deny` key but checks the rule text only after login, so it is
  `unverified`.
- **A project-root ignore file by delivery rule 3**: `.cursorignore`, which
  the Cursor CLI and GUI both read, and `.crushignore` for Crush. Crush has no
  path-scoped deny rule.

Agents with none of these report it `unsupported`: Codex, Kimi, Muse, MiniMax,
Goose and ZCode. It is a hint that keeps content out of the model's context,
not a confinement; confinement is the sandbox's `blacklist-paths`.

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
    - Grok: `[features] telemetry = "off"`, or env `GROK_TELEMETRY_ENABLED`.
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
    - Grok: `[memory] enabled = false`, or env `GROK_MEMORY=0`.
    - Qwen: `memory.enableManagedAutoMemory`.
    - ZCode: `features.memory`.
  - `unverified`: MiniMax `memory.enabled` and `beta.autoMemory`.
  - `unsupported`: Kimi, Muse (it has memory tools but no switch),
    Antigravity, Cursor, OpenCode, Amp, Crush.
- **`commit-attribution = none`**:
  - Supported: - Claude Code: `attribution: {commit: "", pr: ""}`. The older
    `includeCoAuthoredBy` is deprecated. - Copilot: `includeCoAuthoredBy: false`. - Cursor: `attribution: {attributeCommitsToAgent: false,
attributePRsToAgent: false}`. - Amp: `amp.git.commit.coauthor.enabled` and
    `amp.git.commit.ampThread.enabled` set to `false`. - Crush: `options.attribution.trailer_style = "none"` and
    `generated_with = false`.
  - `unsupported(account-controlled)`: Codex. It adds a co-author trailer
    under the ChatGPT workspace's `commit_attribution_enabled` claim and has
    no local switch.
  - No attribution to remove: Gemini, OpenCode, Grok, Kimi, Muse, MiniMax and
    Antigravity add none, so `none` is reported `delivered` with no setting
    written.
  - Others: `unverified`.

## Terminal presentation

User scope only (a repository cannot set them; they are reported
`ignored: not a user layer` when it tries). The layers read are the user's own:
the user file, the account's managed file, and the invoking user's environment,
`--config` and flags; the system, organisation, team, workspace and repository
layers are not.

| Key                             | Type                        | Meaning                                                                                                                                                   |
| ------------------------------- | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.ui.theme`         | `auto` \| `dark` \| `light` | The agent's terminal colour theme, mapped to the agent's nearest theme.                                                                                   |
| `agent-config.ui.notifications` | bool                        | Whether the agent rings the terminal or posts desktop notifications. Agent Harbor's own [notification routing](../Notification-Routing.md) is unaffected. |
| `agent-config.ui.status-line`   | argv array                  | A command whose output the agent shows as its status line.                                                                                                |

Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md#secondary-model-default-context-exclusion-terminal-presentation)):

- **Theme**:
  - Claude Code: `theme`.
  - Codex: `tui.theme`.
  - Gemini: `ui.theme`.
  - Grok: `[ui] theme`.
  - Muse: `tui.terminal_background`.
  - Kimi: `theme` in `tui.toml`.
  - OpenCode: `theme` in `tui.json`.
  - MiniMax: a `<name>/light` or `<name>/dark` theme id.
  - `partial`: Copilot `theme`, which has no `dark` or `light` value.
  - `unsupported`: Cursor, Crush, Antigravity, Amp.
- **Notifications**:
  - Codex: `tui.notifications`.
  - Gemini: `general.enableNotifications`.
  - Copilot: `notifications` and `beep`.
  - Cursor: `notifications`.
  - Crush: `options.notifications = "disabled"`.
  - Antigravity: `notifications`.
  - Amp: `--no-notifications`.
  - Kimi: `[notifications] enabled` in `tui.toml`.
  - OpenCode: `attention.notifications` in `tui.json`.
  - `unverified`: Claude Code `preferredNotifChannel`, Grok
    `[ui.notifications] method`, MiniMax `tui.notifications`.
  - `unsupported`: Muse, which has no off switch.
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

OpenCode and Kimi keep these keys in a TUI file separate from their main
configuration. The launcher writes that file too.
