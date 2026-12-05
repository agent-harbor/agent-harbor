<!-- cspell:words kimi Kimi Moonshot moonshotai statusline -->

# Kimi Code — Configuration Note

> **Status:** a reference note, not an integration. Agent Harbor has **no Kimi
> Code launcher** yet: there is no `AgentSoftware` variant, no adapter in
> `crates/ah-agents`, and no capability facets for it. Adding one follows
> [3rd-Party-Agent-Description-Template.md](3rd-Party-Agent-Description-Template.md)
> (a variant first, then its obligations). This note records the agent's
> configuration surfaces so that
> [Shared Agent Configuration](../Shared-Agent-Configuration/README.md) can
> name a native form for each concept when a launcher exists.

Sources, all checked 2026-12-04: the vendor documentation at
<https://moonshotai.github.io/kimi-code/> (the full text is
<https://moonshotai.github.io/kimi-code/llms-full.txt>), the survey
[Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md](../../docs/research/Agent-Configuration-Survey-2026-12/Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md),
and the installed `kimi` 2.5.3 (package `@moonshot-ai/kimi-code`, MIT), read
without running it beyond `kimi --version`. A fact marked _(bundle)_ was also
found as a string in that package's `dist/` files.

## Overview

- Website and documentation: <https://moonshotai.github.io/kimi-code/>
- Version checked: 2.5.3 (`kimi --version`)
- Lineage: Moonshot AI's TypeScript successor of the Python `kimi-cli`
  (`kimi migrate` imports the old configuration). It is not a fork of another
  agent, and it uses the generic `~/.agents/` directory beside its own home.

## Home directory and files

- `~/.kimi-code/` is the home; `KIMI_CODE_HOME` relocates it _(bundle)_.
- `config.toml` holds the agent settings, `tui.toml` the terminal UI settings
  (themes, custom themes), `mcp.json` the MCP servers _(bundle)_.
- A project has `.kimi-code/`; its `local.toml` holds personal project
  settings and should be ignored by git _(bundle)_.

## Configuration concepts

| Concept              | Kimi Code                                                                                                                                                                                                                                                                                                                                                                     |
| -------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Slash commands       | Skills only, invoked as `/skill:<name>`; plugins may ship `commands/`. A skill declares `arguments: [a, b]` and its body uses `$ARGUMENTS`, `$ARGUMENTS[0]`/`$0`, `$<name>` and `${KIMI_SKILL_DIR}` _(bundle)_; quoting groups words. `type: flow` makes a skill manual-only.                                                                                                 |
| Instruction files    | `~/.kimi-code/AGENTS.md`, `~/.agents/AGENTS.md`, and the project `AGENTS.md` or `.kimi-code/AGENTS.md`. `~/.kimi-code/SYSTEM.md` replaces the main system prompt _(bundle)_. Organisation-managed instructions take priority.                                                                                                                                                 |
| Skills               | Project `.kimi-code/skills` and `.agents/skills`; user `~/.kimi-code/skills` and `~/.agents/skills`; `extra_skill_dirs`; built-ins. Frontmatter beyond the standard: `type` (`prompt`, `inline`, `flow`), `whenToUse`, `disableModelInvocation`, `arguments`. A flat `<name>.md` skill is allowed.                                                                            |
| Subagents            | `.kimi-code/agents`, `.agents/agents`, `~/.kimi-code/agents`, `~/.agents/agents`, `extra_agent_dirs`, plugins; `--agent`, `--agent-file`. Fields `name`, `description`, `whenToUse`, `override`, `tools`, `disallowedTools`, `subagents`; the body is a template (`${base_prompt}`). Claude's `model` field is ignored. Built-ins: coder, explore, plan.                      |
| Hooks                | `[[hooks]]` in `~/.kimi-code/config.toml` **only**: there are no project hooks, by design, besides local plugins. Fields `event`, `matcher` (regex), `command`, `timeout`. About 20 events: Claude Code's set plus `PermissionResult`, `TurnStarted`, `SessionHeartbeat`, `UserPromptQueued` and others. Payloads are snake_case JSON; exit status 2 blocks; hooks fail open. |
| Permissions          | Modes `manual`, `yolo`, `auto` (`default_permission_mode` _(bundle)_, `-y`, `--auto`). `[[permission.rules]]` with `decision = "allow" \| "ask" \| "deny"` and `pattern = "Bash(rm -rf*)"`; deny wins. Rules may also live in a trusted `.kimi-code/local.toml`; a `[workspace]` trust gate; `dangerous_command_guard`; agent-level `tools`/`disallowedTools`.                |
| Model and effort     | `-m <alias>`, `default_model`, `[models."<id>"]` with `support_efforts` and `default_effort`, `[thinking] effort`, `[secondary_model]` for subagents _(bundle)_, `[providers.*]`.                                                                                                                                                                                             |
| MCP servers          | `~/.kimi-code/mcp.json` and the project `.kimi-code/mcp.json`; a project entry may partially override a user entry of the same name.                                                                                                                                                                                                                                          |
| Ignore files         | None. File search uses ripgrep, so it honours `.gitignore`.                                                                                                                                                                                                                                                                                                                   |
| ACP                  | `kimi acp` serves the Agent Client Protocol over stdio _(bundle)_.                                                                                                                                                                                                                                                                                                            |
| Plugins              | `kimi.plugin.json` or `.kimi-plugin/plugin.json` _(bundle)_.                                                                                                                                                                                                                                                                                                                  |
| Telemetry            | `telemetry = true` by default in `config.toml`.                                                                                                                                                                                                                                                                                                                               |
| Status line, theming | `[statusline] command`; themes and custom themes in `tui.toml`.                                                                                                                                                                                                                                                                                                               |
| Managed policy       | Organisation-managed policy overrides user settings.                                                                                                                                                                                                                                                                                                                          |

## What a launcher would need

- **Delivery:** Kimi Code reads its home from `KIMI_CODE_HOME`, so a launcher
  can own the session's home and deliver every user-level artifact there
  (delivery rule 1 of
  [Shared Agent Configuration § Delivery](../Shared-Agent-Configuration/README.md#delivery-where-translated-artifacts-go)).
  Hooks have no project scope, so they can be delivered only that way.
- **Skills and commands:** `.agents/skills/<name>/SKILL.md` is read at both
  the user and the project scope, the same location Codex, Gemini CLI,
  Copilot and Amp read.
- **ACP:** `kimi acp` is the likely integration path, as for the other
  agents with an `acp` subcommand.
