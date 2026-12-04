---
title: Shared Agent Configuration — Instructions and Rules
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode goosehints mdc -->

# Instructions and scoped rules

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> [SAC-AREQ2](README.md#sac-areq2-every-configuration-concept-that-third-party-agents-share-has-agent-harbor-configuration-values)
> and SAC-AREQ3.

Every surveyed agent reads standing instructions from Markdown files
(`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `QWEN.md`, `.goosehints`, …), at a user
level and per project. Several also read **scoped rules**: instruction files
that apply always, only to matching paths, when the model judges them
relevant, or when the user names them (`.claude/rules/`, `.cursor/rules/*.mdc`,
`.agents/rules/`, `.github/instructions/`).

The repository's own instruction files stay the repository's. These keys add
the **user's and organisation's** instructions to every agent, and make every
agent read the repository's `AGENTS.md`.

## Keys

### `agent-config.instructions`

| Key         | Type                     | Meaning                                                                                                               |
| ----------- | ------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| `text`      | file-reference string    | Instructions added to every session, as the agent's user-level instructions.                                          |
| `files`     | array of file references | More instruction files, concatenated after `text` in order.                                                           |
| `agents-md` | bool, default `true`     | Make every agent read the workspace's `AGENTS.md` files, including agents that by default prefer their own file name. |
| `inherit`   | bool, default `true`     | `false` drops the `text` and `files` of every lower layer.                                                            |

Merge: `text` and `files` from every layer are concatenated, system first and
CLI last, each preceded by a comment naming its layer. A layer stops the
inheritance with `inherit = false`.

### `agent-config.rules.<name>`

| Key                             | Type                                                | Meaning                                                                            |
| ------------------------------- | --------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `text` / `file`                 | file-reference string / file reference              | The rule. Exactly one.                                                             |
| `apply`                         | `always` \| `paths` \| `model-decision` \| `manual` | When the rule is in context. Default `always`.                                     |
| `paths`                         | array of globs                                      | Required with, and only with, `apply = "paths"`; relative to the workspace root.   |
| `description`                   | string                                              | Required with `model-decision` and `manual`: what the model or user selects it by. |
| `agents`, `enabled`, `required` | as for commands                                     |                                                                                    |

## Delivery

Instructions travel through the agent's **native instruction location** when
it has a session-private one, so they are part of the agent's cached system
prefix; otherwise through Agent Harbor's system-prompt delivery
(`lite` append, [Configuration.md § System prompt delivery](../Configuration.md));
otherwise they are prepended to the first user turn and the launch report says
so (`partial: first-turn only`).

`agents-md = true` is translated as: Gemini and Qwen `context.fileName`
including `AGENTS.md`; Claude Code an `@AGENTS.md` import in the delivered
user-level instructions when the workspace has an `AGENTS.md` and a
`CLAUDE.md` (Claude Code reads `AGENTS.md` itself only when no `CLAUDE.md`
exists); Goose `CONTEXT_FILE_NAMES` including `AGENTS.md`; nothing for agents
that already read it (Codex, Copilot, Cursor, OpenCode, Amp, Grok, agy, ZCode,
Kimi).

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

| Agent           | User-level instructions                                                   | Scoped rules (`apply` values supported)                                                                                             |
| --------------- | ------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code     | `CLAUDE.md` in the session home's `.claude/`, or `--append-system-prompt` | `.claude/rules/<name>.md` with `paths:` (`always`, `paths`)                                                                         |
| Codex CLI       | `$CODEX_HOME/AGENTS.md`                                                   | none (Codex `rules/` are command policy): `always` folded into instructions                                                         |
| Gemini CLI      | `GEMINI.md` in the session's `.gemini/`                                   | none: `always` folded                                                                                                               |
| Qwen Code       | `QWEN.md` in the session's `.qwen/`                                       | none: `always` folded                                                                                                               |
| Copilot CLI     | `$COPILOT_HOME/copilot-instructions.md`                                   | `$COPILOT_HOME/instructions/<name>.instructions.md` with `applyTo:` (`always`, `paths`)                                             |
| Cursor CLI      | none user-level on disk (settings UI): `lite` append                      | `.cursor/rules/<name>.mdc`, delivery rule 3 (all four)                                                                              |
| OpenCode        | `AGENTS.md` in the session's config dir, or `instructions: [...]`         | none: `always` folded                                                                                                               |
| Amp             | `AGENTS.md` in the session's `~/.config/amp/`                             | included files with `globs:` (`always`, `paths`)                                                                                    |
| Goose           | `.goosehints` in the session's config dir                                 | none: `always` folded                                                                                                               |
| Grok Build      | `$GROK_HOME/rules/<name>.md`                                              | rules are always loaded (`always`)                                                                                                  |
| Antigravity CLI | `AGENTS.md` in the session's `~/.gemini/`                                 | `config/rules/<name>.md` with `trigger:` (all four; a rule without `trigger` is dropped by agy, so the translator always writes it) |
| ZCode           | `~/.zcode/AGENTS.md` in the session home                                  | none: `always` folded                                                                                                               |
| Muse, MiniMax   | `AGENTS.md`-based; `unverified`                                           | `unverified`                                                                                                                        |

"Folded" means an `always` rule becomes part of the user-level instructions; a
rule with another `apply` value is reported `unsupported` for that agent, since
loading it always would change its meaning.
