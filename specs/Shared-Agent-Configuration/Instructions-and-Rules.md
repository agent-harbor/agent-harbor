---
title: Shared Agent Configuration — Instructions and Rules
status: proposed
last_updated: 2026-12-08
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode goosehints mdc applyTo alwaysApply -->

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

Instructions travel through the first of these steps the agent's
[configuration facet](README.md#capability-facets-and-the-launch-report)
allows, and the launch report names the step:

1. The agent's **native user-level instruction file** (the `instructions`
   record's form), at its session-private location under the
   [delivery rules](README.md#delivery-where-translated-artifacts-go), so
   the instructions are part of the agent's cached system prefix. Every row
   below names a file in the agent's user-level location, so a launch on the
   user's own home (`--home-isolation host`), or one whose managed home
   already holds that file, goes on to the next step.
2. Agent Harbor's **system-prompt delivery** (`lite` append,
   [Configuration.md § System prompt delivery](../Configuration.md)): the
   facet's `system-prompt` feature, supported where the agent's launcher
   carries an appended system prompt (Claude Code's
   `--append-system-prompt`). Codex's launcher has a channel of this kind
   (`-c developer_instructions=…`), but agent-config instructions are not
   routed through it yet, so Codex's record lists the feature unsupported
   with that reason. A system prompt the launch already carries (a
   role prompt) keeps its mode and gains the instructions after its own
   text. Reported `delivered`, naming the channel and why the file was not
   used.
3. The **first user turn**: the facet's `first-turn` feature, supported for
   every CLI agent, and only when the launch has an initial prompt to
   prepend to. Reported `partial: first-turn only`, with why the earlier
   steps were not used.

Otherwise each value is reported `unsupported` with the reasons. The text
delivered is each layer's `text` and `files`, then the `always` rules folded
into the instructions, each headed by an HTML comment naming its layer (or
rule); a file reference that cannot be read is reported `unsupported` and
left out.

**The session preamble** (☐ pending approval, SAC-M8, 2026-12-08). Step 1's
file also carries Agent Harbor's own session preamble for an agent with no
system-prompt channel, when the launch has an initial prompt
([Configuration.md § The session preamble of an `assembly` launch](../Configuration.md#the-session-preamble-of-an-assembly-launch)).
The preamble heads the file, under the comment
`<!-- Agent Harbor: this session's instructions (the session preamble) -->`,
and the instructions above follow it, so the order is the one an appended
system prompt has: Agent Harbor's text, then the user's. The file is written
for the preamble alone when no instructions are configured. The launch then
gives the agent its prompt alone as the first user turn. When step 1 is not
available (no file form, a facet that does not deliver it, no
session-private location, the location occupied), the preamble stays in
front of the first user turn, and instructions that fall to step 3 go in
front of it, as before. The preamble is not an `agent-config` value and has
no line in the launch report.

`agents-md = true` is translated as:

- Gemini CLI: `context.fileName` listing the user's context file names (or
  `GEMINI.md`) and `AGENTS.md`, in the workspace's `.gemini/settings.json`
  under delivery rule 3 (only when that file is neither tracked nor present,
  excluded from git for the session and removed at teardown). Gemini CLI
  adds `context.fileName` to its own `GEMINI.md` (gemini-cli 0.68.0
  `packages/cli/src/config/config.ts`, `setGeminiMdFilename`). Its system
  settings and system defaults are not usable: Gemini CLI 0.68.0 reads them
  only from a file and directory root owns (measured 2026-12-06: a
  session-owned `GEMINI_CLI_SYSTEM_DEFAULTS_PATH` file is skipped with "is
  not owned by root"), and its user settings in the managed home are the
  launcher's. Workspace settings outrank the user's and are read only in a
  folder Gemini CLI trusts (Agent Harbor's non-interactive launches trust it;
  an interactive launch asks), so the line is `partial` and says so. When
  the system settings set `context.fileName` without `AGENTS.md`, or the
  workspace already has a `.gemini/settings.json` without it, the value is
  reported `unsupported` with the file's name instead of written; a layer
  that already lists `AGENTS.md` is reported `delivered`.
- Qwen Code: the same setting, but no settings document of the session's own
  is verified for it (its launcher owns the home's `settings.json`), so its
  facet record is `unsupported` with that reason, and the value is reported
  `unsupported`, the default `true` included, until one is.
- Claude Code: an `@`-import of the workspace's `AGENTS.md` in the delivered
  user-level `CLAUDE.md` when the directory the agent starts in has an
  `AGENTS.md` and a `CLAUDE.md` (or `.claude/CLAUDE.md`). Claude Code reads
  `AGENTS.md` itself only when no `CLAUDE.md` exists. The import names the
  file by its absolute path, because an import resolves relative to the file
  that holds it, which is the user-level `CLAUDE.md`. Only the instruction
  file can carry an import: when the instructions take step 2 or 3, the
  value is reported `unsupported` with the reason.
- Nothing for agents that already read it: Codex, Copilot, Cursor,
  OpenCode, Amp, Grok, agy, ZCode, Kimi, and Goose, whose
  `CONTEXT_FILE_NAMES` defaults to `.goosehints` and `AGENTS.md` since
  v1.14.0 (goose `crates/goose/src/hints/load_hints.rs`).

`agents-md = false` adds nothing; for an agent that reads `AGENTS.md` itself
it is reported `unsupported` ("Agent Harbor cannot stop it"). A report line
for the default `true` appears only when the agent needs something for it:
when it is delivered, or when it cannot be.

## Rules

A rule's `apply` value is a feature of the facet's `rules` record. A value the
agent supports is delivered in its native rule form; any other is reported
`unsupported` with the reason, never delivered with a wider apply (a `paths`
or `manual` rule is not loaded always). The forms:

| Form                       | `always`               | `paths`                                           | `model-decision`                          | `manual`                  |
| -------------------------- | ---------------------- | ------------------------------------------------- | ----------------------------------------- | ------------------------- |
| folded                     | joins the instructions | —                                                 | —                                         | —                         |
| Claude Code `.md`          | no frontmatter         | `paths:` (a list)                                 | —                                         | —                         |
| Copilot `.instructions.md` | `applyTo: "**"`        | `applyTo:` (comma-separated)                      | —                                         | —                         |
| Cursor `.mdc`              | `alwaysApply: true`    | `globs:` (comma-separated), `alwaysApply: false`  | `description:`, `alwaysApply: false`      | `alwaysApply: false` only |
| Amp included file          | joins the instructions | `globs:` (a list), `@`-mentioned from `AGENTS.md` | —                                         | —                         |
| Grok Build `.md`           | no frontmatter         | —                                                 | —                                         | —                         |
| Antigravity `.md`          | `trigger: always_on`   | `trigger: glob`, `globs:` (comma-separated)       | `trigger: model_decision`, `description:` | `trigger: manual`         |

Cursor picks a rule's type from its frontmatter (`alwaysApply`, then
`globs`, then `description`), so only the field the `apply` value needs is
written. Every Antigravity rule carries `trigger:`, since agy drops a rule
without it.

A `paths` rule's globs are workspace-relative. They are written as they are
where the agent matches them relative to the workspace root (Claude Code,
Copilot, Cursor). A comma-separated list cannot carry a glob with a comma
(`*.{ts,tsx}`), so such a rule is refused there. Antigravity matches `globs`
against absolute paths and file names (agy 1.5.5's built-in
`migrate-workflows` skill), so each glob is anchored at the workspace's
absolute path; a workspace path with glob characters is refused. Amp prefixes
a glob with `**/`, below every directory, so only globs that already start
with `**/` keep their meaning; any other is refused.

An `always` rule whose own file finds no location this launch can use is
folded into the instructions instead (the report says why). An Amp `paths`
rule is in context only through the `@`-mention in Amp's user-level
`AGENTS.md`, so it is delivered only when the instructions take step 1.

Rule files go to these locations under the delivery rules: Claude Code
`.claude/rules/` (home, then workspace), Copilot `.copilot/instructions/`
(home), then `.github/instructions/` (workspace), Cursor CLI `.cursor/rules/`
(workspace only: `~/.cursor/rules` is read by self-hosted workers alone),
Grok Build `$GROK_HOME/rules/` (home), Antigravity `.gemini/config/rules/`
(home), then `.agents/rules/` (workspace), Amp
`.config/amp/agent-config-rules/` (home).

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

| Agent           | User-level instructions                                                                          | Scoped rules (`apply` values supported)                                                                                                                                                            |
| --------------- | ------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code     | `CLAUDE.md` in the session home's `.claude/`; else `--append-system-prompt` (step 2)             | `.claude/rules/<name>.md` with `paths:` (`always`, `paths`)                                                                                                                                        |
| Codex CLI       | `$CODEX_HOME/AGENTS.md`                                                                          | none (Codex `rules/` are command policy): `always` folded into instructions                                                                                                                        |
| Gemini CLI      | `GEMINI.md` in the session's `.gemini/`                                                          | none: `always` folded                                                                                                                                                                              |
| Qwen Code       | `QWEN.md` in the session's `.qwen/`                                                              | none: `always` folded                                                                                                                                                                              |
| Copilot CLI     | `$COPILOT_HOME/copilot-instructions.md`                                                          | `$COPILOT_HOME/instructions/<name>.instructions.md` with `applyTo:` (`always`, `paths`)                                                                                                            |
| Cursor CLI      | none user-level on disk (settings UI), and no system-prompt channel: first user turn (`partial`) | `.cursor/rules/<name>.mdc`, delivery rule 3 (all four)                                                                                                                                             |
| OpenCode        | `AGENTS.md` in the session's config dir, or `instructions: [...]`                                | none: `always` folded                                                                                                                                                                              |
| Amp             | `AGENTS.md` in the session's `~/.config/amp/`                                                    | `always` folded; `paths` as a file `@`-mentioned from that `AGENTS.md`, with `globs:` (only globs starting with `**/`)                                                                             |
| Goose           | `.goosehints` in the session's config dir                                                        | none: `always` folded                                                                                                                                                                              |
| Grok Build      | `$GROK_HOME/rules/<name>.md`                                                                     | rules are always loaded (`always`)                                                                                                                                                                 |
| Antigravity CLI | `AGENTS.md` in the session's `~/.gemini/`                                                        | `config/rules/<name>.md` in the session's `~/.gemini/` with `trigger:` (all four; a rule without `trigger` is dropped by agy, so the translator always writes it; globs anchored at the workspace) |
| ZCode           | `~/.zcode/AGENTS.md` in the session home                                                         | none: `always` folded                                                                                                                                                                              |
| Muse, MiniMax   | `AGENTS.md`-based, `unverified`: first user turn (`partial`)                                     | `unverified`                                                                                                                                                                                       |

"Folded" means an `always` rule becomes part of the user-level instructions; a
rule with another `apply` value is reported `unsupported` for that agent, since
loading it always would change its meaning.
