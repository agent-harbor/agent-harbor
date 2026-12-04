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

`<agent>` is an `--agent` spelling. Effort maps to: Claude Code `--effort`;
Codex `model_reasoning_effort` (`max` → `xhigh`); Copilot `--effort`; Antigravity
`--effort`; Muse `--reasoning-effort` (`low`…`max` → `low`…`ultra`); Grok
`default_reasoning_effort`; Cursor's `effort=` model parameter; Kimi
`[thinking] effort`; OpenCode the model's variant; Gemini, Qwen, Goose, Amp:
`unsupported` (Amp's modes choose the model and effort together).

## Session environment

`agent-config.env` is a table of variable names to strings, set in the agent
process's environment. **Security-critical** (a variable such as an API base
URL or a preload path changes where the agent sends data or what it runs).
Secrets do not belong here: a credential is an Extension `[[credentials]]`
entry injected from the vault. A name that a launcher sets itself (the proxy
and credential variables) is refused with an error naming the launcher.

## Context exclusion

| Key                                      | Type                               | Meaning                                                    |
| ---------------------------------------- | ---------------------------------- | ---------------------------------------------------------- |
| `agent-config.context.ignore`            | array of gitignore-syntax patterns | Files the agent must not read or index. Union over layers. |
| `agent-config.context.respect-gitignore` | bool                               | Whether the agent skips git-ignored files when searching.  |

`ignore` is delivered as a session-private ignore file where the agent reads
one from a configurable path (Gemini `context.fileFiltering.customIgnoreFilePaths`,
Qwen `customIgnoreFiles`), as `deny` `read(...)` permission rules where the
agent has them (Claude Code, Copilot, Cursor, Antigravity, Grok, OpenCode,
Amp), and as `.cursorignore` by delivery rule 3 for the Cursor GUI. Agents with
neither (Codex, Goose, ZCode, Muse, MiniMax) report it `unsupported`. It is a
hint that keeps content out of the model's context, not a confinement;
confinement is the sandbox's `blacklist-paths`.

## Agent behaviour switches

| Key                               | Type                      | Meaning and native forms                                                                                                                                                                                                                                                                                                                           |
| --------------------------------- | ------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.telemetry`          | bool                      | `false` turns off the agent's usage telemetry where it has a switch: Claude Code `DISABLE_TELEMETRY`, Codex `analytics.enabled`, Gemini `telemetry.enabled` and `privacy.usageStatisticsEnabled`, Qwen `telemetry`, Grok `GROK_TELEMETRY_ENABLED`, Kimi `telemetry`, OpenCode and Copilot to be measured. Agents without one report `unsupported`. |
| `agent-config.auto-memory`        | bool                      | Whether the agent keeps its own memory between sessions: Claude Code `autoMemoryEnabled`, Codex `features.memories`, Qwen `memory.enableManagedAutoMemory`, Grok `[memory]`, ZCode `features.memory`, Gemini `experimental.autoMemory`.                                                                                                            |
| `agent-config.commit-attribution` | `agent-default` \| `none` | Whether the agent adds itself to commits it makes (co-author trailers, "Generated with" lines): Claude Code `attribution` / `includeCoAuthoredBy`, Cursor `attribution`, Amp `amp.git.commit.coauthor.enabled` and `ampThread.enabled`; others `unverified`.                                                                                       |

## Terminal presentation

User scope only (a repository cannot set them; they are reported
`ignored: not a user layer` when it tries).

| Key                             | Type                        | Meaning                                                                                                                                                                          |
| ------------------------------- | --------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.ui.theme`         | `auto` \| `dark` \| `light` | The agent's terminal colour theme, mapped to the agent's nearest theme.                                                                                                          |
| `agent-config.ui.notifications` | bool                        | Whether the agent rings the terminal or posts desktop notifications. Agent Harbor's own [notification routing](../Notification-Routing.md) is unaffected.                        |
| `agent-config.ui.status-line`   | argv array                  | A command whose output the agent shows as its status line (Claude Code `statusLine`, Qwen `ui.statusLine`, Copilot `statusLine.command`, Kimi `[statusline]`, Grok status line). |
