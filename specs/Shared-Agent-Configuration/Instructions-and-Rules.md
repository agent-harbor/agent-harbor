---
title: Shared Agent Configuration — Instructions and Rules
status: proposed
last_updated: 2026-12-28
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
   record's form), at its user-level location under the
   [delivery rules](README.md#delivery-where-translated-artifacts-go), so
   the instructions are part of the agent's cached system prefix. That
   location is in the agent's home: an Agent Harbor-managed home is shared
   by the agent's concurrent sessions, so it is not private to a session,
   and text about one workspace (`agents-md`'s import or copy, below) never
   goes there. Every row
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

### `agents-md`

Serves: SAC-AREQ6, SAC-AREQ7; settled in design review on 2026-12-27, with
"measure first"; the principles are the operator's statements of 2026-12-16
(SAC-AREQ7 to 10).
Implemented except the proxy's read injection (SAC-M16 phase 2c for the
session-start trigger, phase 2d for the nested one). The chain is `plan`
in `crates/ah-agents/src/agent_config/agents_md.rs`; Antigravity CLI's flag
edit is `edit_answer` in `crates/llm-api-proxy/src/agent_config_delivery.rs`.

`agents-md = true`, the default, makes the launched agent read the
workspace's `AGENTS.md`: the file at the repository root, and each
`AGENTS.md` in a directory between the root and the directory the agent
starts in. The default applies to every launch, whether or not any layer has
an `agent-config` section or an Extension contributes a piece.

**Native loading.** The agent reads the file itself where its facet record's
`native` feature says so. Agent Harbor adds nothing then, and the report line
says `delivered`, "native", with the version the record was measured on.
Where the native loading holds only under a condition the record names
(`partial(<condition>)`), Agent Harbor checks the condition at launch
(`native_check`) and delivers when it does not hold. A condition the launch
cannot check, because the model provider's answer decides it, sends the
chain to the proxy step. A record whose `support` is `unverified` delivers
nothing: whether the agent already reads the file is not known, and a second
copy is not added blindly.

**Delivery.** An agent that does not read the file natively, or whose
condition does not hold, gets it through the first of these its facet record
allows, in the order of SAC-AREQ7: configuring the agent (steps 1 to 3),
then the proxy (step 4), and the last resort (steps 5 and 6) only where no
proxy step is available. Steps 1 to 3 use the agent's own instruction
mechanism under the
[delivery rules](README.md#delivery-where-translated-artifacts-go):
session-private first, never a tracked file, a workspace file only when it
is untracked and absent before the launch, excluded for the session and
removed at teardown. The record's form names the agent's step
(`NativeForm::AgentsMd`, `AgentsMdStep` in
`crates/ah-scenario-format/src/agent_question/config_facet.rs`).

1. **Setting**: the agent's context file-name setting lists `AGENTS.md`
   after the agent's own names, in a settings document the session owns.
   The setting is written only where it takes effect: when a settings layer
   that outranks the session's document sets the names without `AGENTS.md`,
   or that document already exists without it, nothing is written and the
   chain goes on; a layer that already lists `AGENTS.md` is reported
   `delivered`. Where the agent reads the session's document only under a
   condition of its own, such as a folder it trusts, the line is `partial`
   and names the condition. An agent with no settings document of the
   session's own goes on to the next step. Which document each agent's
   session owns, and the layers that outrank it, are
   `agents_md_setting_site` and `plan_gemini_context_file_name`
   (`crates/ah-agents/src/agent_config/instructions.rs`).
2. **Import**: an `@`-import of each `AGENTS.md`, by absolute path, in an
   instruction file private to this session, for an agent whose native
   loading is turned off by an instruction file of its own beside the
   workspace. The file is in a directory of the session's own (delivery
   rule 1) that the agent is told to read instructions from
   (`private_site`). An import resolves relative to the file that holds it,
   hence the absolute path. A file the agent does not follow an import to,
   such as one outside its start directory (naming that file's directory
   with `--add-dir` does not make Claude Code follow it), is copied instead
   (step 3).
3. **Copy**: the text of each `AGENTS.md` the agent does not read, root
   first, each headed by an HTML comment naming its absolute path, in an
   instruction file private to this session. A copy is taken at launch: an
   edit during the session is not seen, and a nested `AGENTS.md` outside the
   start directory's ancestors is not included, so the line is `partial` and
   names both losses. The text is copied as it is: an `@`-import line inside
   a copied `AGENTS.md` resolves relative to the session's instruction file,
   not the workspace, so a relative import there may not reach its file.
4. **Proxy**: a response edit of Agent Harbor's LLM API proxy
   ([Proxy-Delivery.md](Proxy-Delivery.md)), when a proxy relays the
   agent's model traffic: for Antigravity CLI, turning on the experiment
   flag that gates its rule loading (`ANTIGRAVITY_RULE_FLAG`), and for any
   other agent a read of each `AGENTS.md` injected into the conversation's
   first response, in the agent's own read-tool form, only where a measured
   turn covers the provider and model the launch uses
   ([Proxy-Delivery.md § The tool result comes back](Proxy-Delivery.md#the-tool-result-comes-back)).
   The file reaches the
   model as the agent's own tool result, read at the time, so an edit during
   the session is seen on the next read. A nested `AGENTS.md` below the start
   directory is injected once the agent touches its directory, for an agent
   whose `nested` feature does not load it on touch (phase 2d, not
   implemented yet).
5. **System prompt**, the last resort: only for a launch with no proxy in
   the path, an agent whose `proxy-read` record is not `supported`, or a
   provider and model no measured turn covers (or that the launch cannot
   tell), the
   same text through Agent Harbor's system-prompt delivery (step 2 of the
   instructions chain), with the losses of step 3.
6. **First user turn**, the last resort after step 5: the same text in front
   of the launch's first turn (step 3 of the instructions chain): `partial`,
   first turn only.

Steps 2 and 3 write text about one workspace, so they use only a location
private to the session: the session's own directory, never the agent's
user-level instruction file in its home. An Agent Harbor-managed home is
shared by every concurrent session of the agent, in any workspace, and a
host-home launch's home is the user's own; a workspace's `AGENTS.md` imported
or copied there would reach sessions of other workspaces. An agent that reads
instructions from no such location takes the next step, and its line says
why (`NO_PRIVATE_SITE`).

**The launch report.** Every local launch's report has one
`agent-config.instructions.agents-md` line for the launched agent:

| Result        | Detail                                                                                                                                                                        |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `delivered`   | "native: the agent reads it itself (measured on `<version>`)", or the delivery used and where (setting, import, copy, proxy flag edit, proxy read injection through `<tool>`) |
| `partial`     | the delivery used and what is lost (a condition the agent reads the setting under, a copy's snapshot and nested files, first turn only)                                       |
| `unsupported` | why neither native loading nor any step reaches the agent                                                                                                                     |

`agents-md = false` adds nothing. For an agent that reads `AGENTS.md`
natively its line is `unsupported` ("the agent reads it itself; Agent Harbor
cannot stop it"); for any other agent it is `delivered` ("nothing added").
A workspace with no `AGENTS.md` between the repository root and the start
directory gets an `ignored` line saying so.

Antigravity CLI's proxy step is its flag edit: with a proxy in the path its
line is `delivered`, naming the proxy's flag edit as the route
(`EXPERIMENT_FLAG_ROUTE`), and its rules and instructions lines name the
same route
([Proxy-Delivery.md § Antigravity CLI's experiment flag](Proxy-Delivery.md#antigravity-clis-experiment-flag)).
The read injection is not implemented yet (SAC-M16 phase 2c), and no agent
has a measured `proxy-read` record, so every
other agent whose chain would reach it takes the last resort (steps 5 and 6)
instead.

**The facet record.** The configuration facet's `instructions.agents-md`
record of each agent and version scope
([Agent-Capability-Model.md § Configuration Facet](../Agent-Capability-Model.md#configuration-facet))
holds:

- `support`: whether `AGENTS.md` reaches the agent at all, natively or
  through `native_form`: `supported`, `partial(<what is lost>)`,
  `unsupported(<reason>)` or `unverified`;
- `native_form`: the configuring step for the agent (setting, import, copy),
  absent where native loading needs none; the proxy step reads the agent's
  `proxy-read` record ([Proxy-Delivery.md § The tool map](Proxy-Delivery.md#the-tool-map));
- `features`:
  - `native`: the agent reads the workspace-root `AGENTS.md` at startup by
    itself: `supported`, `partial(<condition>)` where it does so only under a
    condition, which the record names, or `unsupported`;
  - `nested`: a nested `AGENTS.md` is read: `supported` at startup,
    `partial("on touch")` when the agent reads it only once it works in that
    directory, `partial("start directory")` when it reads only the start
    directory's ancestors, or `unsupported`;
  - `user-level`: the agent reads a user-level `AGENTS.md`, or
    `unsupported`.

The records are the `instructions.agents-md` entries of `RECORDS` in
`crates/ah-scenario-format/src/agent_question/config_facet_records.rs`, with
the features `AGENTS_MD_NATIVE`, `AGENTS_MD_NESTED` and
`AGENTS_MD_USER_LEVEL`. A `measured` record names the agent version and the
measurement; a record resting on the agent's source or documentation says so
(`Basis::Documented`). The measurement is
`sac_m16_measures_native_agents_md_loading`
(`crates/ah-cli/tests/agent_config_sac_m16.rs`): each installed agent is
launched through `ah` against the stand-in provider with dummy credentials,
in a git workspace holding a root `AGENTS.md`, a nested `pkg/AGENTS.md` and
`pkg/notes.txt`, with a user-level `AGENTS.md` in its private home, and the
stand-in's answer reads `pkg/notes.txt` with the agent's own file-reading
tool. `native` is the root file in the first turn with Agent Harbor's
delivery off (`agents-md = false`); `nested` is `pkg/AGENTS.md` when the
agent starts in the root (`partial("start directory")`: only when started in
`pkg/`; `partial("on touch")`: after the read); `user-level` is the probed
file. What each variant showed is held to `EXPECTED` in that test, so a new
agent version, or behaviour that changed, fails it until it is re-measured
and the record amended.

Agent Harbor delivers an `AGENTS.md` only when it is a regular file inside
the repository: the file is not a symbolic link, no directory
between the repository root and the file is one, its path takes no `..`
step, and its canonical path is under the repository root's. When Agent
Harbor reads one (a copy or the last resort), it opens the file without
following a link, reads it only if it is still the file it checked, and
reads at most 1 MiB. Any other `AGENTS.md` of the chain is reported by path
on its own `agent-config.instructions.agents-md.not-read` line (`ignored`)
and never read by Agent Harbor; an agent that reads `AGENTS.md` itself
decides for itself whether it reads that file.

## Rules

A rule's `apply` value is a feature of the facet's `rules` record. A value the
agent supports is delivered in its native rule form; any other is reported
`unsupported` with the reason, never delivered with a wider apply (a `paths`
or `manual` rule is not loaded always).

A `paths` rule the agent's native form cannot carry (no `paths` support, or a
glob its form refuses, below) goes to the proxy (SAC-AREQ7, SAC-AREQ9): its
text is written to a session-private rule file, and the proxy injects a read
of that file once the agent touches a workspace path its globs match
([Proxy-Delivery.md § The read injection](Proxy-Delivery.md#the-read-injection)).
It is reported `delivered` through the proxy, and `unsupported` only where no
proxy is in the path or the agent's `proxy-read` record is not `supported`;
it is never folded into the instructions, which would load it always. This
route is phase 2d and not implemented yet: until then such a rule is reported
`unsupported` with its reason (the agent's `rules` record, or the form's
refusal of its globs). The forms:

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
`.config/amp/agent-config-rules/` (home). The GUI launchers' rule locations
are the launcher's (`rule_sites` in `crates/ah-agents/src/agent_config/rules.rs`):
the application's user-level rule location only when the application runs
with a home of the session's own and reads one, otherwise the workspace.
Production launches reach the user's own application, so their rules go to
the workspace ([README.md § Delivery](README.md#delivery-where-translated-artifacts-go)).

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
| Cursor GUI      | `unverified`: not delivered                                                                      | the application's own rule form (the facet's records, `config_facet_records.rs`): from the first release on which each delivered rule loaded under all four `apply` values; unverified before it   |
| Antigravity GUI | `unverified`: not delivered                                                                      | the application's own rule form (the facet's records, `config_facet_records.rs`): from the first release on which each delivered rule loaded under all four `apply` values; unverified before it   |
| OpenCode        | `AGENTS.md` in the session's config dir, or `instructions: [...]`                                | none: `always` folded                                                                                                                                                                              |
| Amp             | `AGENTS.md` in the session's `~/.config/amp/`                                                    | `always` folded; `paths` as a file `@`-mentioned from that `AGENTS.md`, with `globs:` (only globs starting with `**/`)                                                                             |
| Goose           | `.goosehints` in the session's config dir                                                        | none: `always` folded                                                                                                                                                                              |
| Grok Build      | `$GROK_HOME/rules/<name>.md`                                                                     | rules are always loaded (`always`)                                                                                                                                                                 |
| Antigravity CLI | `AGENTS.md` in the session's `~/.gemini/`, read only under its rule flag                         | `config/rules/<name>.md` in the session's `~/.gemini/` with `trigger:` (all four; a rule without `trigger` is dropped by agy, so the translator always writes it; globs anchored at the workspace) |
| ZCode           | `~/.zcode/AGENTS.md` in the session home                                                         | none: `always` folded                                                                                                                                                                              |
| Muse            | `AGENTS.md`-based, `unverified`: first user turn (`partial`)                                     | `unverified`                                                                                                                                                                                       |
| MiniMax Code    | `~/.minimax/AGENTS.md` in the session home                                                       | `unverified`                                                                                                                                                                                       |

"Folded" means an `always` rule becomes part of the user-level instructions; a
rule with another `apply` value is reported `unsupported` for that agent, since
loading it always would change its meaning.
