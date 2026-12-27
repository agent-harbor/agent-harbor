---
title: Shared Agent Configuration — Commands
status: proposed
last_updated: 2026-12-09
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
| `agents`        | array of agent names  | Deliver only to these agents (their [configuration names](Agent-Specific.md#agent-names)). Absent: every agent.                         |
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
placeholder left untranslated. A feature the agent supports with a loss (the
"Placeholders available" column below names each) delivers the command
`partial`, with the loss.

An agent that expands commands only in its interactive session (the
facet's `headless` feature is `unsupported`; Copilot CLI) gets them in an
interactive launch only: a headless launch reports each command
`unsupported` with that reason and writes nothing, and a launch whose mode is
not known (`ah agent-config preview`) reports it `partial`. A command whose
native name is one of the agent's own commands (Copilot CLI's `/review`) is
`unsupported`, because the built-in runs instead.

**A command as the launch prompt** (☐ pending approval, SAC-M8, 2026-12-09).
A command line given as the launch's prompt (`ah copilot "/review src/lib.rs"`)
reaches the agent as that line, starting a user turn of its own, as if typed:
an agent with a system-prompt channel gets the line alone as its first turn,
and for an interactive launch of an agent with no channel, whose first turn
carries Agent Harbor's session preamble, the recorder types the line into the
running session once the agent has answered the preamble
([Configuration.md § The launch prompt of an `assembly` launch](../Configuration.md#the-launch-prompt-of-an-assembly-launch)).
Where that section's conditions do not hold, the line follows the preamble in
the first turn, and an agent that recognises a command only at the start of a
turn does not expand it. A headless launch is one of those: it has no running
session to type into, so its one turn is the preamble followed by the line.
The launch report says so: in a headless launch whose prompt is a command
line, the command the line names (the line's first word is its native name)
is reported `partial`, not `delivered`, when the launch's one turn carries
anything in front of the line (the session preamble, or instructions
delivered in the first turn), with that loss as its detail. The command is
in the agent, but the launch prompt does not run it. An agent with a
system-prompt channel gets the line alone as its turn, so the command stays
`delivered` there; a command already reported otherwise keeps its line
(☐ pending approval, SAC-M8, 2026-12-09; operator decision of 2026-12-09).

The translation is exact or refused; it never guesses. Where an agent cannot
spell something, the command is `unsupported` with the reason:

- **A literal `$`.** `$$` becomes Codex's `$$`, and a plain `$` elsewhere.
  Claude Code, Cursor and OpenCode have no escape for `$`, so a literal `$`
  directly before a digit, `{`, `ARGUMENTS` or another `$` is refused there
  (feature `literal`).
- **Text the agent would expand.** Literal `{{args}}` for Gemini and Qwen,
  `{{`/`{%` for Goose's Jinja, and `` !` `` for Claude Code and OpenCode are
  refused (feature `literal`).
- **Claude Code's `` !`…` `` and `@path`** need whitespace before them
  (measured: `` x=!`cmd` `` is not run), so the translator inserts one space
  before a shell or file form that follows a non-space character, and one
  after an `@path` that is followed by a non-space character. A shell command
  containing a backtick, or a path containing whitespace, is refused there.
- **Named arguments** become positions (`$file` is `$0` in Claude Code and
  `$1` in Cursor and OpenCode), except in Codex, whose named form is
  `$FILE`, passed as `FILE=value`; the prompt's argument hint then reads
  `FILE=<file>`.
- **Goose** takes one parameter: `$ARGUMENTS` is `{{ args }}`, a named argument
  its own name, `$N` `arg<N>`; a second parameter is refused.
- **Model and subagent.** `model` is carried where the facet records the
  native form's `model` feature supported (Claude Code, OpenCode) and is a
  `partial` loss, with the facet's reason, elsewhere. A `model` naming a tier
  (`fast`, `balanced`, `strongest`) resolves first, through the resolver
  subagents use ([Session-Settings.md](Session-Settings.md#model-and-reasoning-effort));
  a tier with no model for the agent is a `partial` loss. `subagent` is
  carried where the facet records the form's `subagent` feature supported:
  Claude Code writes `context: fork` and `agent: <subagent>` (both are needed;
  `agent` alone runs in the main conversation) and OpenCode `agent:
<subagent>` and `subtask: true`, and the command's request is then made as
  that subagent, with its prompt and tools (measured 2026-12-06 on 2.1.322
  and 1.19.5). It names the subagent as the subagents emitter delivers it.
  Elsewhere it is a `partial` loss with the facet's reason (Gemini CLI's
  command file has only `prompt` and `description`) and the command runs in
  the main conversation.
- **A `prompt-file` reference** is read at launch relative to its layer's file
  (`~/` and absolute paths as written); `ah-lib://` and `ah-db://` references
  are not resolved at launch yet and make the command `unsupported`. An
  Extension's `prompt_file` is relative to the Extension directory.

`agents` excludes an agent by design: the report lists the command as
`ignored` ("for … only") in the other agents' launches, and its `required`
does not apply there.

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

Facts from the [survey](../../docs/research/Agent-Configuration-Survey-2026-12/README.md),
2026-12-04, corrected by the SAC-M2 measurements of the same day. "Native
name" is what the user types. "Measured" means the native file was placed in a
session-private home or workspace of the installed agent, the agent was run
with the command typed, and the model request it sent (captured by a local
endpoint) carried the expanded template; the plan's SAC-M2 Implementation
Details record each run. A row that says `unverified` delivers nothing and is
reported so.

| Agent (launcher)                    | Facet (version measured)                                                                                                                                           | Native form and delivery                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Native name                           | Placeholders available                                                                                                                                                                           |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Claude Code                         | supported (2.1.322)                                                                                                                                                | `.claude/commands/<ns>/<name>.md` (frontmatter `description`, `argument-hint`, `model`, `context`, `agent`) in a session directory named with `--add-dir` (rule 1). A `--plugin-dir` plugin's commands are namespaced `/<plugin>:<name>`, so commands do not use it                                                                                                                                                                                                                                                                                                                        | `/<name>`, `/<ns>:<name>`             | `$ARGUMENTS`; `$N` **0-based** (`$1` → `$0`), quotes group; `` !`cmd` `` after whitespace; `@path` after whitespace (partial: the file is attached, not inlined); no escape for `$`              |
| Codex CLI                           | unsupported (0.167.1)                                                                                                                                              | `$CODEX_HOME/prompts/<name>.md` existed before 0.118.0 (openai/codex `48144a7fa4` removed it); 0.167.1 answers `/prompts:<name>` with "Unrecognized command". Releases before 0.118.0 are `unverified`                                                                                                                                                                                                                                                                                                                                                                                     | (`/prompts:<name>` before 0.118.0)    | (before 0.118.0: `$ARGUMENTS`, `$1`–`$9`, named `$UPPER` as `KEY=value`, `$$`)                                                                                                                   |
| Gemini CLI                          | supported (0.68.0)                                                                                                                                                 | `.gemini/commands/<ns>/<name>.toml` (`description`, `prompt`) in the managed home (rule 2) or the workspace (rule 3)                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `/<name>`, `/<ns>:<name>`             | `{{args}}` (= `$ARGUMENTS`); `!{…}` (partial: asks unless the session auto-approves, and appends a `[Shell command … terminated by signal 0]` note); `@{…}`; no positional                       |
| Qwen Code                           | unverified (not installed on the measuring host)                                                                                                                   | `.qwen/commands/<ns>/<name>.md` (frontmatter `description`), managed home or workspace                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `/<name>`, `/<ns>:<name>`             | as Gemini (survey)                                                                                                                                                                               |
| GitHub Copilot CLI                  | supported (1.0.105), interactive only                                                                                                                              | a user-invocable skill `.copilot/skills/<name>/SKILL.md` (`disable-model-invocation: true`) in the managed home. Copilot CLI expands it only in its interactive session (typed into the TUI); a headless launch (`--prompt`) sends the typed line unexpanded, so a headless launch reports the command `unsupported` and writes nothing, and a launch of unknown mode (`ah agent-config preview`) reports it `partial`. A command named like one of Copilot CLI's own slash commands (`/review`, `/plan`, `/diff`, …; `copilot help commands`) is `unsupported`: the built-in runs instead | `/<name>`                             | `$ARGUMENTS` (measured); no positional; shell and file inclusion unverified                                                                                                                      |
| Cursor CLI                          | supported (2026.11.10-731fb78)                                                                                                                                     | `.cursor/commands/<name>.md`, plain Markdown, managed home or workspace. Subdirectories are not read, so `:` namespaces are flattened to `-`                                                                                                                                                                                                                                                                                                                                                                                                                                               | `/<name>`, `/<ns>-<name>`             | `$ARGUMENTS`; `$N` 1-based (partial: split at spaces, quotes not grouped); arguments appended when there is no placeholder; no shell, no file; no escape for `$` (the survey's "none" was wrong) |
| OpenCode                            | supported (1.19.5)                                                                                                                                                 | `opencode/commands/<ns>/<name>.md` (frontmatter `description`, `model`, `agent`, `subtask`) under the managed home's `.config` (rule 2), or `.opencode/commands/` in the workspace                                                                                                                                                                                                                                                                                                                                                                                                         | `/<name>`, `/<ns>/<name>`             | `$ARGUMENTS`; `$N` 1-based, quotes group (partial: the last placeholder takes the remaining words); `` !`cmd` ``; no file inclusion; no escape for `$`                                           |
| Amp                                 | unverified (0.0.1794369644: listed, not invoked)                                                                                                                   | a skill `.config/amp/skills/<name>/SKILL.md` (managed home) or `.agents/skills/` (workspace); `amp skill list` lists both, but invoking one needs a logged-in Amp, which the measuring host lacks                                                                                                                                                                                                                                                                                                                                                                                          | `/<name>`                             | none                                                                                                                                                                                             |
| Goose                               | unverified (not installed)                                                                                                                                         | a recipe (`parameters`, `prompt` with Jinja `{{ name }}`) plus a `slash_commands` entry in the user's `config.yaml`, which delivery does not edit                                                                                                                                                                                                                                                                                                                                                                                                                                          | `/<name>`                             | one parameter; more only with defaults                                                                                                                                                           |
| Grok Build                          | supported (1.0.77)                                                                                                                                                 | `$GROK_HOME/commands/<name>.md` (frontmatter `description`, `argument-hint`) in the managed home. Subdirectories are not read (`:` flattened to `-`); the workspace's `.grok/commands/` loads only in a folder Grok trusts, so it is not used                                                                                                                                                                                                                                                                                                                                              | `/<name>` (`/user:<name>` also works) | `$ARGUMENTS`; `$N` **0-based** (partial: split at whitespace, quotes not grouped); arguments appended when there is no placeholder; no named, no shell, no file; no escape for `$`               |
| Antigravity CLI (agy)               | unverified (1.5.5: no skill loaded)                                                                                                                                | a skill (every skill is a `/<name>` command): `.gemini/antigravity-cli/skills/` or the workspace's `.agents/skills/`. Against a local test backend agy loaded no skill from any documented location, so nothing could be observed                                                                                                                                                                                                                                                                                                                                                          | `/<name>`                             | none documented                                                                                                                                                                                  |
| ZCode                               | unverified (never probed: a probe may open its GUI)                                                                                                                | `commands/<name>.md` in a session plugin                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `/<name>`                             | `$ARGUMENTS` (survey)                                                                                                                                                                            |
| Muse                                | unsupported (1.4.15)                                                                                                                                               | skills (`$XDG_CONFIG_HOME/muse/skills`, `.agents/skills`) are read but never expanded (the arguments follow the whole file); command directories are ignored; only a plugin installed with `muse plugins install` expands, in the TUI only, and delivery does not install plugins                                                                                                                                                                                                                                                                                                          | —                                     | (an installed plugin's commands: `$ARGUMENTS` only)                                                                                                                                              |
| MiniMax Code                        | unsupported (0.7.6)                                                                                                                                                | no command directory or plugin command is listed; a skill typed as `/<name>` reaches the model unexpanded, its arguments only in the user's own message                                                                                                                                                                                                                                                                                                                                                                                                                                    | —                                     | none                                                                                                                                                                                             |
| Cursor, Antigravity (GUI launchers) | the facet's records: supported from the release SAC-M9 measured (listed by the application, not invoked: invoking a command needs a sign-in), unverified before it | the application's own command form, at its user-level location in the home the application runs with when that home is the session's own (rule 2), otherwise in the workspace (rule 3), which is every production launch ([README.md § Delivery](README.md#delivery-where-translated-artifacts-go)). The forms and locations are the launcher's (`command_sites` in `crates/ah-agents/src/agent_config/commands.rs`)                                                                                                                                                                       | `/<name>`                             | as the facet's records give (`config_facet.rs`)                                                                                                                                                  |

Where an agent offers both a command file and a user-invocable skill, the
launcher uses the one that keeps the bare `/<name>`.

The Facet column, the native form and dialect, the placeholders and the
per-command `model` and `subagent` fields are recorded in the Agent Capability Model's
configuration facet
([Agent-Capability-Model.md § Configuration Facet](../Agent-Capability-Model.md#configuration-facet),
`ah_scenario_format::agent_question::config_facet`), keyed by agent and
version scope: a measured `supported` row holds from the version measured
onward, and an older or unknown version is `unverified`. The launcher renders
the recorded form and owns its delivery locations
(`ah_agents::agent_config::commands::render` and `command_sites`).

## Examples

```toml
[agent-config.commands.review]
description = "Review a file for correctness bugs"
argument-hint = "<file> [focus]"
arguments = ["file", "focus"]
prompt = "Review $file for correctness bugs. Focus on: $focus."
# feature set {arguments, positional}: delivered to Claude Code, OpenCode,
# Cursor CLI and Grok Build (partial in the last three); unsupported in
# Gemini CLI (no positional arguments) and Codex (no custom prompts).

[agent-config.commands."git:summary"]
description = "Summarise the branch"
prompt = "Summarise this branch for a PR description:\n!{git log --oneline origin/agents..HEAD}"
# feature set {shell}: security-critical; Gemini shows /git:summary (partial),
# Claude Code shows /git:summary from a subdirectory of its commands, OpenCode
# /git/summary.
```

## Verification each agent needs

The test for an agent launches it through Agent Harbor with a configured
command, types `/<native name> <args>` into its prompt (through the scenario
harness or a recorded session), and asserts that the submitted user turn the
agent sends to its model contains the expanded template. Asserting only that
the native file was written does not satisfy SAC-AREQ1.
