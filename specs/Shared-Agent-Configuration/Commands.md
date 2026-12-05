---
title: Shared Agent Configuration — Commands
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode -->

# Commands (user-defined slash commands)

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> [SAC-AREQ1](README.md#sac-areq1-user-defined-slash-commands-are-declared-once-and-work-in-every-agent-that-has-them).

A **command** is a name the user types after `/` in an agent's prompt, with
optional arguments, that enters a prompt template with the arguments
substituted. Agent Harbor declares it once; each launched agent gets it in its
native form.

## Keys

`agent-config.commands.<name>` is a table. `<name>` is lowercase ASCII letters,
digits and `-`, optionally namespaced with `:` (`git:commit`); each part is 1–64
characters.

| Key             | Type                  | Meaning                                                                                                                                 |
| --------------- | --------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `description`   | string                | One line shown in the agent's command list. Required.                                                                                   |
| `prompt`        | file-reference string | The template. Exactly one of `prompt` and `prompt-file`.                                                                                |
| `prompt-file`   | file reference        | The template, from a file.                                                                                                              |
| `argument-hint` | string                | Shown while typing, e.g. `<file> [focus]`.                                                                                              |
| `arguments`     | array of names        | Names for the positional arguments, in order (`["file", "focus"]`). Names are `[a-z][a-z0-9_]*`.                                        |
| `model`         | string                | Run the command on this model (an agent-neutral model name, see [Session-Settings.md](Session-Settings.md#model-and-reasoning-effort)). |
| `subagent`      | string                | Run the command in this subagent ([Subagents.md](Subagents.md)) instead of the main conversation.                                       |
| `agents`        | array of agent names  | Deliver only to these agents (the `--agent` spellings). Absent: every agent.                                                            |
| `enabled`       | bool, default `true`  | `false` removes a command a lower layer declared. A table with only `enabled` is a toggle ([README § The model](README.md#the-model)).  |
| `required`      | bool, default `false` | Fail the launch when the command cannot be delivered to the launched agent.                                                             |

## Template language

One neutral syntax, translated per agent:

| Placeholder    | Meaning                                                                                                        |
| -------------- | -------------------------------------------------------------------------------------------------------------- |
| `$ARGUMENTS`   | Everything the user typed after the command name, verbatim.                                                    |
| `$1` … `$9`    | Positional arguments, split as a POSIX shell splits words (quotes group).                                      |
| `$<name>`      | The positional argument `arguments` names (`$file` is `$1` when `arguments = ["file", …]`).                    |
| `$$`           | A literal `$`.                                                                                                 |
| `!{<command>}` | The output of a shell command, run when the command is used. Security-critical ([README](README.md#security)). |
| `@{<path>}`    | The contents of a file, relative to the workspace root.                                                        |

A template with no placeholder gets the arguments appended after a blank line,
which is what every surveyed agent does natively.

The grammar is strict, so a typo is an error when the layer loads rather than
text the agent receives:

- any other `$<identifier>` is an unknown placeholder, and `$0`, `$10` and a
  `$` before anything else are errors (write `$$` for a literal `$`);
- inside `!{…}`, `$ARGUMENTS`, `$1`…`$9`, `$<name>` and `$$` are still
  placeholders, while any other `$` is the shell's and passes through
  unchanged (`!{echo $HOME}`);
- `!{` and `@{` need a matching `}`; braces nest inside them, so
  `!{awk '{print $NF}' f}` is one block; an empty block is an error;
- an `@{…}` path is relative to the workspace root: not absolute, not `~`, and
  no `..` component.

A `prompt-file` template is checked by the same rules when the file is read at
launch.

A template's **feature set** is the set of placeholder kinds it uses
(`arguments`, `positional`, `shell`, `file`). A command is delivered to an
agent only when the agent supports its whole feature set; otherwise it is
reported `unsupported` with the missing feature. It is never delivered with a
placeholder left untranslated.

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

Facts from the [survey](../../docs/research/Agent-Configuration-Survey-2026-12/README.md),
2026-12-04. "Native name" is what the user types. Each row is verified by the
milestone that implements it; until then its facet is `unverified`.

| Agent (launcher)                    | Native form                                                                                                                                                                    | Native name                                              | Placeholders available                                                               |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Claude Code                         | `commands/<name>.md` in a session plugin (`--plugin-dir`) or the session home's `.claude/commands/`; frontmatter `description`, `argument-hint`, `arguments`, `model`, `agent` | `/<name>` (home) or `/<plugin>:<name>`                   | all; `$N` is **0-based** (`$1` → `$0`), `!` + backticks for shell, `@path` for files |
| Codex CLI                           | `$CODEX_HOME/prompts/<name>.md` (deprecated upstream in favour of skills; top level only, so `:` namespaces are flattened to `-`)                                              | `/prompts:<name>`                                        | `$ARGUMENTS`, `$1`–`$9`, named as `$UPPER` given `KEY=value`                         |
| Gemini CLI                          | `commands/<path>.toml` under the session's `.gemini/`; `prompt`, `description`                                                                                                 | `/<ns>:<name>`                                           | `{{args}}` (= `$ARGUMENTS`), `!{…}`, `@{…}`; no positional                           |
| Qwen Code                           | `commands/<path>.md` under the session's `.qwen/`; frontmatter `description`                                                                                                   | `/<ns>:<name>`                                           | as Gemini                                                                            |
| GitHub Copilot CLI                  | a user-invocable skill (`skills/<name>/SKILL.md`, `disable-model-invocation: true`) in a session skill directory                                                               | `/<name>`                                                | `$ARGUMENTS` (to be measured)                                                        |
| Cursor CLI                          | `commands/<name>.md` under the session's `.cursor/` (plain Markdown, arguments appended)                                                                                       | `/<name>`                                                | none (append only)                                                                   |
| OpenCode                            | `commands/<path>.md`; frontmatter `description`, `agent`, `model`, `subagent`                                                                                                  | `/<ns>/<name>`                                           | `$ARGUMENTS`, `$1`…, backtick shell; no file inclusion                               |
| Amp                                 | a user-invocable skill                                                                                                                                                         | `/<name>`                                                | none                                                                                 |
| Goose                               | a recipe (`parameters`, `prompt` with Jinja `{{ name }}`) plus a `slash_commands` entry in the session's `config.yaml`                                                         | `/<name>`                                                | one argument; more only with defaults                                                |
| Grok Build                          | `commands/<name>.md` under the session's `.grok/` (legacy) or a user-invocable skill                                                                                           | `/<name>` (`/user:<name>` if it clashes with a built-in) | `argument-hint`; substitution to be measured                                         |
| Antigravity CLI (agy)               | a skill (every skill is a `/<name>` command)                                                                                                                                   | `/<name>`                                                | none documented                                                                      |
| ZCode                               | `commands/<name>.md` in a session plugin                                                                                                                                       | `/<name>`                                                | `$ARGUMENTS`                                                                         |
| Muse, MiniMax Code                  | plugin commands / skills; undocumented                                                                                                                                         | —                                                        | `unverified`                                                                         |
| Cursor, Antigravity (GUI launchers) | the workspace's command or skill files, delivery rule 3 only                                                                                                                   | `/<name>`                                                | as their CLI counterparts                                                            |

Where an agent offers both a command file and a user-invocable skill, the
launcher uses the one that keeps the bare `/<name>`.

## Examples

```toml
[agent-config.commands.review]
description = "Review a file for correctness bugs"
argument-hint = "<file> [focus]"
arguments = ["file", "focus"]
prompt = "Review $file for correctness bugs. Focus on: $focus."
# feature set {arguments, positional}: delivered to Claude Code, Codex,
# OpenCode; unsupported in Gemini CLI and Qwen (no positional arguments).

[agent-config.commands."git:summary"]
description = "Summarise the branch"
prompt = "Summarise this branch for a PR description:\n!{git log --oneline origin/agents..HEAD}"
# feature set {shell}: security-critical; Gemini and Qwen show /git:summary,
# Claude Code shows /git:summary from a subdirectory of its commands.
```

## Verification each agent needs

The test for an agent launches it through Agent Harbor with a configured
command, types `/<native name> <args>` into its prompt (through the scenario
harness or a recorded session), and asserts that the submitted user turn the
agent sends to its model contains the expanded template. Asserting only that
the native file was written does not satisfy SAC-AREQ1.
