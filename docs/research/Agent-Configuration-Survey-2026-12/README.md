<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

# Survey: configuration concepts shared by third-party coding agents (2026-12-04)

Requested by the operator on 2026-12-04 as the input to
[Shared Agent Configuration](../../../specs/Shared-Agent-Configuration/README.md).
Three research passes, each over a group of agents, read Agent Harbor's
per-agent specs on `origin/agents`, then the vendors' current documentation,
then the locally installed CLIs where present (read-only). Every fact carries
its confidence: **D** vendor docs on 2026-12-04, **L** the local CLI, **S** an
Agent Harbor spec only, **M** the researcher's knowledge, not confirmed.

| Report                                                                                     | Agents                                                                                                                                                                      |
| ------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [Claude-Codex-Gemini-Qwen-Copilot.md](Claude-Codex-Gemini-Qwen-Copilot.md)                 | Claude Code 2.1.322, Codex CLI 0.169.0, Gemini CLI 0.68.0, Qwen Code, GitHub Copilot CLI                                                                                    |
| [Cursor-OpenCode-Amp-Goose-Crush.md](Cursor-OpenCode-Amp-Goose-Crush.md)                   | Cursor CLI and Agents Window (renamed Grok Build on 2026-11-30), OpenCode 1.19.5 / 2, Amp, Goose 1.61.1, Crush 0.105.0                                                      |
| [Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md](Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md) | Antigravity (agy 1.5.23), Grok Build (grok 1.0.77), Muse 1.4.15, ZCode 3.17.2, MiniMax Code 0.7.6, Kimi Code 2.5.3, and the cross-agent standards (AGENTS.md, Agent Skills) |
| [Agent-Specific-Concepts.md](Agent-Specific-Concepts.md)                                   | Every agent above: concepts beyond the first design (SAC-AREQ4), which two or more agents share, and which only one has                                                     |

## Concepts found, and how widely they are shared

| Concept                                                                                                                                      | How widely (from the reports) | Design                                                                                                         |
| -------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------- | -------------------------------------------------------------------------------------------------------------- |
| User-defined slash commands / prompt templates (directly or as user-invocable skills)                                                        | nearly all                    | [Commands.md](../../../specs/Shared-Agent-Configuration/Commands.md)                                           |
| Instruction files (AGENTS.md and agent-specific names)                                                                                       | all                           | [Instructions-and-Rules.md](../../../specs/Shared-Agent-Configuration/Instructions-and-Rules.md)               |
| Scoped rules (path globs, model-decided, manual)                                                                                             | several                       | same                                                                                                           |
| Skills (SKILL.md)                                                                                                                            | all                           | Extensions `[[skills]]`, plus `agent-config.skills`                                                            |
| Custom subagents                                                                                                                             | most                          | [Subagents.md](../../../specs/Shared-Agent-Configuration/Subagents.md)                                         |
| Lifecycle hooks                                                                                                                              | nearly all                    | [Hooks.md](../../../specs/Shared-Agent-Configuration/Hooks.md)                                                 |
| Permission rules and approval modes                                                                                                          | all                           | [Permissions.md](../../../specs/Shared-Agent-Configuration/Permissions.md)                                     |
| Model and reasoning effort                                                                                                                   | all                           | [Session-Settings.md](../../../specs/Shared-Agent-Configuration/Session-Settings.md)                           |
| MCP servers                                                                                                                                  | all                           | Extensions `[[mcp_servers]]`, plus `agent-config.mcp-servers`                                                  |
| Ignore files / context exclusion                                                                                                             | several                       | Session-Settings.md                                                                                            |
| Session environment variables                                                                                                                | about half                    | Session-Settings.md                                                                                            |
| Telemetry switch, auto-memory, commit attribution                                                                                            | about half                    | Session-Settings.md                                                                                            |
| Theme, notifications, status line                                                                                                            | about half                    | Session-Settings.md                                                                                            |
| Plugins and marketplaces                                                                                                                     | most                          | already Extensions `[[plugins]]`                                                                               |
| The agent's own sandbox                                                                                                                      | 10 agents                     | [Agent-Sandbox.md](../../../specs/Shared-Agent-Configuration/Agent-Sandbox.md)                                 |
| Vim editing, compaction                                                                                                                      | 10 agents each                | [Session-Settings.md](../../../specs/Shared-Agent-Configuration/Session-Settings.md)                           |
| Language servers; additional directories; render mode; thinking display; checkpointing                                                       | 5–7 agents each               | [LSP.md](../../../specs/Shared-Agent-Configuration/LSP.md); Session-Settings.md                                |
| Session retention, turn limit, disabled tools, external editor, secondary model, key bindings                                                | 4–6 agents each               | Session-Settings.md                                                                                            |
| Subagent switch, web tools, shell, shell timeout, tips, transcript detail, reading other agents' files, dangerous-command guard              | 3 agents each                 | Session-Settings.md                                                                                            |
| Output style, fallback models, tool environment, ask-user, session titles, prompt history, context window, costs, non-interactive time limit | 2 agents each                 | Session-Settings.md                                                                                            |
| Concepts of one agent only                                                                                                                   | 42 studied, over 14 agents    | [Agent-Specific.md](../../../specs/Shared-Agent-Configuration/Agent-Specific.md), plus the native pass-through |

## Findings that matter beyond this design

- Several of Agent Harbor's per-agent specs in `specs/3rd-Party-Agents/` are out
  of date against the vendors' documentation (each report ends with a list):
  Codex profiles, approval policies and hooks; Gemini skills, subagents and the
  policy engine; Copilot hooks, skills paths and `COPILOT_HOME`; Cursor hooks
  and the Grok Build rename; OpenCode 2's schema; Amp's hooks and modes; Goose
  hooks and providers; Crush's `crushrc`. Milestone SAC-M0 corrects them.
- `.agents/skills/` is now read by nearly every agent; `.claude/` paths are read
  by Copilot, Qwen, Grok, Cursor, OpenCode, Amp, Goose and MiniMax as a
  compatibility layer.
- **Do not probe ZCode with `zcode --help`.** It opens the ZCode desktop
  application, installs a Finder service (`~/Library/Services/Open in
ZCode.workflow`) and writes `~/.zcode/v2/crash`. It happened during this survey.
- Gemini CLI's documentation says it was replaced by the Antigravity CLI on
  2026-06-18 for unpaid and Google One users.
