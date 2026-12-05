---
title: Shared Agent Configuration
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode goosehints -->

# Shared Agent Configuration

> **Status:** ☐ Proposed, 2026-12-04. The configuration keys, their
> validation, merge and consent gate are implemented (SAC-M1); nothing is
> delivered to an agent yet (SAC-M2 onwards). The implementation plan is
> [2026-12-04-Shared-Agent-Configuration.milestones.org](../../milestones/2026-12-04-Shared-Agent-Configuration.milestones.org).
> The survey this design rests on is
> [docs/research/Agent-Configuration-Survey-2026-12/](../../docs/research/Agent-Configuration-Survey-2026-12/README.md).

## Overview

Most third-party coding agents that Agent Harbor launches let their user
configure the same handful of things: slash commands that expand into a prompt
template, instruction files, scoped rules, skills, custom subagents, lifecycle
hooks, permission rules, the model and its reasoning effort, MCP servers, the
files the agent must not read, and a few session preferences. Each agent spells
them in its own files and formats. A user of several agents writes every
command, subagent and hook several times, once per agent.

Shared Agent Configuration lets that user declare each of them **once**, as
ordinary Agent Harbor configuration under the `agent-config` section. At launch,
Agent Harbor translates the effective values into the launched agent's native
form, through the same translator that already delivers
[Extensions](../Extensions.md) (skills, MCP servers, plugins, credentials).
Whatever an agent cannot host is reported, never silently dropped.

## Authoritative Requirements

Stated by the operator on 2026-12-04: "most third party agents in agent harbor
support /slash commands, including user-defined slash commands that enter
prompt templates. Please conduct a survey to find some other shared
configuration concepts. For each such configuration concept, design and add
configuration values in agent harbor."

### SAC-AREQ1: User-defined slash commands are declared once and work in every agent that has them

☐ Proposed. A user-defined slash command, a name that enters a prompt template
with the user's arguments, is declared once in Agent Harbor's configuration
and is available in every Agent Harbor–launched agent that supports
user-defined commands. Why: the operator uses many agents and wants one
definition of each command. Observed: a command `review` declared in user
configuration; in a session of each supporting agent launched by Agent Harbor,
typing `/review src/lib.rs` (or the agent's namespaced form of it, named in the
launch report) submits the template with `src/lib.rs` substituted.

### SAC-AREQ2: Every configuration concept that third-party agents share has Agent Harbor configuration values

☐ Proposed. For every configuration concept that several supported agents
share, Agent Harbor has agent-neutral configuration values. The concepts are
those the survey of 2026-12-04 found (the [concept index](#concept-index)).
Why: the same reason as SAC-AREQ1, for the rest of the agents' configuration.
Observed: each concept in the index has keys documented in this spec and in
[Configuration.md](../Configuration.md), and `ah config set` validates them
against the configuration schema.

### SAC-AREQ3: The values take effect in the agents Agent Harbor launches

☐ Proposed (the manager's reading of the request, carried as the operator's
because configuration values that change no agent would not be what was
asked for; the operator may restate it). A value set under `agent-config`
changes the behaviour of every launched agent that can host it, in that
agent's native form. An agent that cannot host it is reported by name, with
the value and the reason. Observed: the launch report of a session lists each
value as delivered or unsupported, and a value reported delivered is in
effect in the agent (checked per concept by the tests the milestones name).

### SAC-AREQ4: Agent-specific configuration concepts have Agent Harbor configuration values too

_Approved 2026-12-04 by ZK (SAC-AREQ4 and its design)._ Stated by the operator on 2026-12-04, reviewing SAC-M1: "My
expectation was that the study will identify both the shared and the
agent-specific concepts and will offer ways to configure both". The survey
lists, for each supported agent, the configuration concepts only that agent
(or too few agents to share a neutral form) has, and Agent Harbor offers a
way to set each of them through its own configuration for the sessions it
launches: named, typed keys under `agent-config.agents.<agent>` for the
concepts the survey studied, and a native pass-through for the rest of the
agent's settings. Why: the operator configures every agent in one place, and
a concept with no neutral form must not be the one thing left to each agent's
own files. Observed: each agent-specific concept in the survey's per-agent
table has a key documented in [Agent-Specific.md](Agent-Specific.md) that `ah
config set` validates; a value set there is in effect in a session of that
agent launched by Agent Harbor and is listed in its launch report.

### SAC-AREQ5: Which configuration values work in which agent version is recorded in the Agent Capability Model

_Approved 2026-12-04 by ZK (SAC-AREQ5 and the configuration facet)._ Stated by the operator on 2026-12-04: "the information which
settings works on which third-party agent version belongs in our agent
capability model that we maintain (it carries this sort of per-version
information)". Why: the capability model already tracks per-version agent
behaviour, and its upkeep workflow re-checks every new release. Observed: for
each (agent, version scope) the model has a configuration facet listing each
Shared Agent Configuration concept and key, shared and agent-specific, as
supported, partial (with what is lost), unsupported (with the reason) or
unverified, with the native form it is delivered as; the translator and the
launch report read support from that facet and from nothing else; a new agent
release gets a facet-diff line from the upkeep check.

## Concept index

| Concept                                                                                                                                                        | Keys                                                                                                                                                                                                                          | Page                                                                  |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| User-defined slash commands (prompt templates)                                                                                                                 | `agent-config.commands.<name>`                                                                                                                                                                                                | [Commands.md](Commands.md)                                            |
| Instructions and scoped rules                                                                                                                                  | `agent-config.instructions`, `agent-config.rules.<name>`                                                                                                                                                                      | [Instructions-and-Rules.md](Instructions-and-Rules.md)                |
| Skills                                                                                                                                                         | `agent-config.skills.<name>`                                                                                                                                                                                                  | [this page](#skills-and-mcp-servers)                                  |
| MCP servers                                                                                                                                                    | `agent-config.mcp-servers.<name>`                                                                                                                                                                                             | [this page](#skills-and-mcp-servers)                                  |
| Custom subagents                                                                                                                                               | `agent-config.subagents.<name>`                                                                                                                                                                                               | [Subagents.md](Subagents.md)                                          |
| Lifecycle hooks                                                                                                                                                | `[[agent-config.hooks]]`                                                                                                                                                                                                      | [Hooks.md](Hooks.md)                                                  |
| Permission rules and approval mode                                                                                                                             | `agent-config.permissions`                                                                                                                                                                                                    | [Permissions.md](Permissions.md)                                      |
| Model and reasoning effort                                                                                                                                     | `agent-config.effort`, `agent-config.agents.<agent>.{model,effort}`                                                                                                                                                           | [Session-Settings.md](Session-Settings.md#model-and-reasoning-effort) |
| Session environment                                                                                                                                            | `agent-config.env`                                                                                                                                                                                                            | [Session-Settings.md](Session-Settings.md#session-environment)        |
| Context exclusion (ignore files)                                                                                                                               | `agent-config.context.{ignore,respect-gitignore}`                                                                                                                                                                             | [Session-Settings.md](Session-Settings.md#context-exclusion)          |
| Telemetry, auto-memory, commit attribution                                                                                                                     | `agent-config.{telemetry,auto-memory,commit-attribution}`                                                                                                                                                                     | [Session-Settings.md](Session-Settings.md#agent-behaviour-switches)   |
| Checkpointing, compaction, turn and time limits, session retention, prompt history, session titles, asking the user, output style, reading other agents' files | `agent-config.{checkpointing,compaction,context-window,max-turns,headless-timeout,session-retention-days,prompt-history,session-titles,ask-user,output-style,output-styles.<name>}`, `agent-config.context.read-other-agents` | [Session-Settings.md](Session-Settings.md#session-behaviour)          |
| Disabled tools, subagent delegation, web tools, shell, tool environment, additional directories, dangerous-command guard                                       | `agent-config.{disabled-tools,subagent-delegation,web-search,web-fetch,shell,shell-timeout-secs,tool-environment,additional-directories,dangerous-command-guard}`                                                             | [Session-Settings.md](Session-Settings.md#tools-and-shell)            |
| Fallback and secondary models                                                                                                                                  | `agent-config.agents.<agent>.{fallback-models,secondary-model}`                                                                                                                                                               | [Session-Settings.md](Session-Settings.md#model-and-reasoning-effort) |
| Theme, notifications, status line, vim mode, editor, screen, thinking display, transcript detail, costs, tips, key bindings                                    | `agent-config.ui.*`, `agent-config.agents.<agent>.keymap`                                                                                                                                                                     | [Session-Settings.md](Session-Settings.md#terminal-presentation)      |
| The agent's own sandbox                                                                                                                                        | `agent-config.agent-sandbox`                                                                                                                                                                                                  | [Agent-Sandbox.md](Agent-Sandbox.md)                                  |
| Language servers                                                                                                                                               | `agent-config.lsp`                                                                                                                                                                                                            | [LSP.md](LSP.md)                                                      |
| Single-agent concepts and the native pass-through                                                                                                              | `agent-config.agents.<agent>.<concept>`, `….native`                                                                                                                                                                           | [Agent-Specific.md](Agent-Specific.md)                                |

A concept that exactly one supported agent has is set under that agent
([Agent-Specific.md](Agent-Specific.md), SAC-AREQ4), and every other native
setting through the agent's native pass-through. A concept stays out of
`agent-config` only where Agent Harbor owns it, and then that key configures
it ([Agent-Specific.md § Concepts Agent Harbor owns](Agent-Specific.md#concepts-agent-harbor-owns)):

- **Plugins and marketplaces**: an Extension's `[[plugins]]` and
  `extensions.<name>.enabled`
  ([Extensions.md](../Extensions.md#the-extension-model)).
- **Folder trust**: the launcher, per session; `manager.auto-answer` decides
  whether Agent Harbor answers an interactive trust prompt, and what a
  repository adds is consented per value ([Security](#security)).
- **Named settings profiles** (Codex `--profile`): Agent Harbor's own layers
  (`--config <file>`) and [execution profiles](../Execution-Profiles.md).
- **Self-update**: `[upgrades]` ([Live-Upgrades.md](../Live-Upgrades.md)).
- **Credentials and provider endpoints**: `[credentials]` and `--llm-api`.

The agents' own checkpointing (`agent-config.checkpointing`) is independent of
Agent Harbor's snapshots and time travel
([Agent-Time-Travel.md](../Agent-Time-Travel.md)), which do not depend on it.

## The model

`agent-config` is one configuration section. Every key under it is a
**task-scoped** key in the sense of
[Configuration.md § Key scopes](../Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys):
it is resolved per task from the task's own layers (system, user, org and team
fragments, repository `.agents/config.toml`, workspace, CLI), so a daemon
started anywhere applies each task's own values.

Named items (`commands.<name>`, `subagents.<name>`, `rules.<name>`,
`skills.<name>`, `mcp-servers.<name>`) are per-name tables, so different scopes
contributing different names accumulate, exactly as
`extensions.<name>.enabled` does
([Extensions.md § Layering](../Extensions.md#layering-defaults--per-task-overrides)).
A scope may remove an inherited item with `enabled = false`. Two scopes
defining the same name resolve by layer precedence, and `ah config <key>
--explain` shows which layer won.

A table that sets only `enabled` is a **toggle**: it removes the definition a
lower layer made (`false`) or restores one a lower toggle removed (`true`). Any
other table is a **definition**, and a higher layer's definition replaces a
lower layer's **whole**; fields are never merged across layers. Consent binds a
complete entry, and an item assembled from two layers' fields is one no layer
wrote (the rule
[`[[branch.ensure-privileged-session-prerequisites]]`](../Configuration.md#branch-ensure-privileged-session-prerequisites)
follows for the same reason). A toggle `enabled = true` that no lower layer's
definition backs is ignored and reported.

Because of these rules the section is never read from the generic deep merge:
one resolver, `ah_config_types::agent_config::resolve_agent_config`, reads
every layer and is the only reader of the section.

Lists (`permissions.allow`, `context.ignore`, `hooks`) follow the merge rule
each page states; the security-critical ones are monotonic (below).

Long-form values (a command's template, a subagent's prompt, an instruction
text) are **file-reference values**
([Configuration.md § File references and virtual files](../Configuration.md#file-references-and-virtual-files)):
inline text, a path relative to the layer's file, an `ah-lib://` asset or an
admin-managed `ah-db://$org/<name>` virtual file.

### Shared first

A concept found in two or more supported agents gets a shared, agent-neutral
key `agent-config.<concept>`, with a native-forms list on its page and
`unsupported` facets for the agents that lack it. An agent-specific key
(`agent-config.agents.<agent>.<concept>`, [Agent-Specific.md](Agent-Specific.md))
exists only for a concept exactly one supported agent has. When a second
agent gains such a concept, it is promoted to a shared key; the agent-specific
key stays accepted for one release as an alias of the shared key's per-agent
form, and each use of it is reported as deprecated by `ah config` and the
launch report.

### Per-agent forms and precedence

Every shared key `agent-config.<key>` also has a **per-agent form**
`agent-config.agents.<agent>.<key>`, with the same name, type and merge rule,
which configures only that agent. `agent-config.agents.<agent>.effort` is the
per-agent form of `agent-config.effort`. A shared concept may also be set in
the agent's own vocabulary through the [native pass-through](Agent-Specific.md#the-native-pass-through),
`agent-config.agents.<agent>.native.<native key>`, again for that agent only.
Named items (`commands.<name>`, …) are restricted to agents by their `agents`
field instead.

For each agent and concept, the delivered value is chosen in two steps:

1. **Layers per key.** Each of the shared key, the per-agent key and the
   native leaf is resolved over the layers by the rules of this section.
2. **Specificity.** The native leaf, if set, wins; else the per-agent key;
   else the shared key. A more specific value set in any layer beats a less
   specific one set in a higher layer: a user-level
   `agents.codex.web-search = false` beats a repository's `web-search = true`
   for Codex, and the repository value still reaches every other agent.

The launch report names the form that supplied each delivered value, and
`ah config <key> --explain` lists a shadowed shared value as shadowed for that
agent. Security-critical keys keep their own rules in each form: a monotonic
key is monotonic within each form, and the more specific form's value still
needs consent when a repository or workspace layer sets it. This precedence is
the manager's default, which the operator may revisit.

### One translator: configuration becomes an implicit Extension

At launch, the resolved `agent-config` section is turned into one **implicit
Extension** named `agent-config` (reserved; no manifest can use the name) and
handed to the Extensions translator together with the task's enabled
Extensions. Extensions gain the same pieces as manifest tables, so an
Extension can ship commands, rules, subagents and hooks as well:

| Configuration key                                        | Extension manifest piece     |
| -------------------------------------------------------- | ---------------------------- |
| `agent-config.commands.<name>`                           | `[[commands]]`               |
| `agent-config.rules.<name>`, `agent-config.instructions` | `[[instructions]]`           |
| `agent-config.subagents.<name>`                          | `[[subagents]]`              |
| `agent-config.hooks`                                     | `[[hooks]]`                  |
| `agent-config.skills.<name>`                             | `[[skills]]` (existing)      |
| `agent-config.mcp-servers.<name>`                        | `[[mcp_servers]]` (existing) |

The Extensions manifest's existing `[[rules]]` table belongs to Active Proxy
packages; instruction rules are therefore `[[instructions]]`.

Permissions, model, environment, context exclusion and the session switches are
session settings, not pieces, and are not Extension manifest fields: an
Extension does not change the user's permission or model choices.

When the implicit Extension and an enabled Extension contribute the same item
name to one agent, the configuration wins and the launch report names the
Extension whose item was shadowed.

## Delivery: where translated artifacts go

Serves: SAC-AREQ3.

A translated artifact is delivered through the first of these an agent offers,
in order:

1. **A launch argument or a session-owned file the launch names**: Claude
   Code's `--settings`, `--agents` and `--plugin-dir`, Codex's `-c` overrides,
   Grok's and Muse's `--agents`, an agent home directory the launcher already
   owns for the session (`CODEX_HOME`, `GROK_HOME`, `KIMI_CODE_HOME` and the
   like, when the launcher sets them).
2. **The agent's user-level location inside the session's own home**, when
   the session runs with an Agent Harbor-managed home or in a sandbox whose
   home is the session's.
3. **A project-level location in the workspace**, only when that path is
   neither tracked nor present before the launch, and is excluded from version
   control for the session through the repository's `.git/info/exclude`. It is
   removed at teardown.

Delivery never rewrites or deletes a file the repository tracks or the user
created. This is the rule the Extensions translator already follows for
Claude Code's MCP servers
([Extensions.md § Per-Agent Translation](../Extensions.md#per-agent-translation)),
generalised to every piece.

When the only native location is the user's own home on a host where the
session shares that home (an unsandboxed local launch), Agent Harbor does
**not** write there: the piece is reported `unsupported` with reason
`no-session-private-location`, so configuration never leaks into the agent's
sessions that Agent Harbor did not launch.

The per-agent choice of delivery is a property of the launcher
(`ah-agents`), recorded beside the capability facets below.

## Capability facets and the launch report

Serves: SAC-AREQ3, SAC-AREQ5.

Which value works in which agent version is the **configuration facet** of the
[Agent Capability Model](../Agent-Capability-Model.md#configuration-facet),
keyed by agent and version scope like its other facets. For each concept and
key of this suite, shared and agent-specific, the facet records `supported`,
`partial(<what is lost>)`, `unsupported(<reason>)` or `unverified`, and the
native form the value is delivered as. The translator, the launch report and
`ah agent-config preview` read support from the facet and from nothing else:
no launcher keeps its own table. `unverified`, the default for a pair nobody
has tested, delivers nothing. The capability model's upkeep workflow re-checks
the facet on every new agent release and reports a facet-diff line.

The native-forms tables on this suite's pages are the design and a dated
snapshot of the facet: each names the date and the agent versions it was
measured on, or says it is documentation only. The facet is the per-version
record.

Every launch produces a **launch report** of the implicit Extension: one line
per item or setting with `delivered`, `partial` (with the loss),
`unsupported` (with the reason), `withheld` (awaiting consent) or `ignored`
(with the reason), the form that supplied it (shared, per-agent or native),
and the native name a command or subagent got (for example `/prompts:review`
in Codex). It is printed by `ah <agent> --show-agent-config`, carried in the
session's events, and shown by `ah agent-config preview --agent <agent>`
without launching anything.

A `partial` or `unsupported` result never fails the launch; a value the user
marks `required = true` (any named item) fails it before the agent starts, with
the report.

## Security

Serves: SAC-AREQ3, while keeping
[Configuration.md § Security-critical keys](../Configuration.md#security-critical-keys-and-the-monotonic-policy-floor).

These keys are **security-critical**:

- `agent-config.hooks` (runs code on the host or in the sandbox),
- `agent-config.permissions` (widens what the agent may do without asking),
- `agent-config.env` (can redirect an agent's API endpoint or preload code),
- `agent-config.mcp-servers.<name>.command` and `.url` (runs or reaches code),
- a command template using shell expansion (`!{…}`).
- `agent-config.agent-sandbox` (monotonic, [Agent-Sandbox.md](Agent-Sandbox.md)),
  `agent-config.lsp.servers.<name>`, `agent-config.shell`,
  `agent-config.tool-environment`, `agent-config.additional-directories`
  and `agent-config.dangerous-command-guard` (monotonic),
- the agent-specific keys [Agent-Specific.md](Agent-Specific.md) marks SC, and
  every leaf of `agent-config.agents.<agent>.native`,
- each of these in its per-agent form too.

They are trust-tiered exactly as `branch.post-create` is: values from system,
org, team and user scopes apply; values a repository or workspace layer
introduces or changes need the user's consent before first use and whenever
their text changes, recorded with the introducing scope;
`ah config --explain-security` lists them. Under a third-party grant,
repository values of these keys are refused unless the grant permits them.
Permission rules are additionally monotonic ([Permissions.md](Permissions.md)).

The unit of consent is one value, and the record is the one
`branch.post-create` uses (`HookConsentStore`: the value's dotted key, the
SHA-256 of its text, the introducing scope):

| Value                                       | Consent key                              | Text hashed                       |
| ------------------------------------------- | ---------------------------------------- | --------------------------------- |
| a hook entry                                | `agent-config.hooks.<id>`                | the entry, as canonical JSON      |
| an `allow` rule                             | `agent-config.permissions.allow`         | the rule                          |
| a looser `approval-mode`                    | `agent-config.permissions.approval-mode` | the mode                          |
| one `env` variable                          | `agent-config.env.<NAME>`                | `NAME=value`                      |
| an MCP server with `command` or `url`       | `agent-config.mcp-servers.<name>`        | the definition, as canonical JSON |
| a command whose inline `prompt` uses `!{…}` | `agent-config.commands.<name>.prompt`    | the template                      |
| an agent-specific SC key or native leaf     | its dotted key                           | the value, as canonical JSON      |

A command whose `prompt-file` template uses `!{…}` is classified when the file
is read at launch, with the same key and the file's text. A value withheld for
consent is treated as absent, so a lower layer's definition of the same item
stays in effect. A toggle `enabled = true` from a repository or workspace layer
that restores a hook, an MCP server or a `!{…}` command a lower layer disabled
turns on what that layer turned off, so it needs consent too, with the key and
text of the definition it restores; until then the item stays removed. `deny` and `ask` rules, a stricter `approval-mode` and
`strict = true` narrow, and apply from any layer without consent.

The classification is the closed security-critical key set
(`SecurityCriticalKey`'s `agent-config.*` entries), so a repository layer cannot
[pin](../Configuration.md#non-overridable-pins-generalized) these keys either.
Under a third-party grant the floor treats them as it treats
`branch.post-create`: a value from a repository or workspace layer, or from the
invoking user's own flags, environment or `--config`, is refused
(`third_party_repo_hook_forbidden` for hooks,
`third_party_repo_agent_config_forbidden` for the rest), and consent cannot
admit it.

An agent's own trust gate (Codex hook hashes, Qwen project-hook
fingerprints, ZCode's `hooks trust grant`) is satisfied by Agent Harbor only
for values that passed the gate above; Agent Harbor never pre-trusts anything
else in the agent's store. A gate wider than one value is never opened to
deliver one: Gemini CLI runs settings hooks only in a trusted folder, and
trusting the folder also admits the repository's own `.gemini/settings.json`,
whose hooks then run after a warning and without consent, so Agent Harbor
delivers Gemini hooks through a session-private extension instead
([Hooks.md § Gemini CLI and folder trust](Hooks.md#gemini-cli-and-folder-trust)).

Agent Harbor's own recording and coordination hooks
([Stackable-Hooks-Coordination-ABI.md](../Stackable-Hooks-Coordination-ABI.md))
are installed beside the user's and are not affected by any `agent-config`
key; a user hook cannot remove or reorder them.

## Skills and MCP servers

`agent-config.skills.<name>` takes `path` (a file reference to a directory
holding `SKILL.md`), `enabled` and `required`. `agent-config.mcp-servers.<name>`
takes the fields of an Extension's `[[mcp_servers]]` entry (`type`, `url`,
`command`, `args`, `env`, `headers`), `enabled` and `required`. A `stdio` (or
`local`) server needs `command` and no `url`; an `http` or `sse` server needs an
`http(s)` `url` and no `command`. Both are translated exactly as the
corresponding Extension pieces are; this section only lets a user declare one
without writing an Extension.

```toml
[agent-config.skills.release-notes]
path = "~/agent-skills/release-notes"

[agent-config.mcp-servers.issues]
type = "http"
url = "https://issues.example.com/mcp"
```

## Example

```toml
# ~/.config/agent-harbor/config.toml
[agent-config]
effort = "high"
commit-attribution = "none"

[agent-config.commands.review]
description = "Review a file for correctness bugs"
argument-hint = "<file> [focus]"
arguments = ["file", "focus"]
prompt = """
Review $file for correctness bugs. Focus on: $focus.
Report each finding with a line number.
"""

[agent-config.subagents.test-writer]
description = "Writes regression tests for a described bug"
tools = ["read", "edit", "shell"]
model = "inherit"
prompt-file = "~/agent-prompts/test-writer.md"

[agent-config.permissions]
deny = ["read(**/.env)", "shell(git push --force*)"]

[[agent-config.hooks]]
event = "post-tool-use"
matcher = "edit"
command = ["just", "fmt-changed"]
```

## Implementation

SAC-M1 (the configuration schema) is implemented:

- `crates/ah-config-types/src/agent_config/`: the per-layer types the schema is
  generated from (`schema.rs`), the checks the schema cannot express
  (`validate.rs`, run by `config-core`'s loader on every layer), and the
  section's resolver with its consent gate and `--explain` text
  (`resolve.rs`); the `agent-config.*` entries of
  `ah_config_types::policy_floor::SecurityCriticalKey`;
- `crates/config-core`: the section in `SchemaRoot` and the loader's
  validation, and `Resolved::agent_config`;
- `crates/ah-cli/src/agent_config_consent.rs`: consent answered from
  `HookConsentStore`, and the `ah config --explain-security` block;
  `ah config <key> --explain` reports the resolver's text.

☐ The rest extends:

- the configuration schema and types: `crates/ah-config-types`, the schema
  snapshot `specs/config.schema.expected.json`;
- the Extension model: `crates/ah-extensions` (new piece kinds, the reserved
  `agent-config` name);
- the translator: `crates/ah-agents/src/extensions_translate.rs` (piece kinds,
  per-agent emitters, `UnsupportedPiece`), and each launcher in
  `crates/ah-agents/src/<agent>.rs` (facets and delivery);
- launch integration: `crates/ah-cli/src/agent/extensions_launch.rs`.
- the configuration facet (SAC-AREQ5):
  `crates/ah-scenario-format/src/agent_question/config_facet.rs`, beside
  `screen_facts.rs`, read by the translator instead of per-launcher constants;
- per-agent forms, agent-specific keys and the native pass-through: the
  per-agent tables under `AgentSettingsEntry` in `crates/ah-config-types`, the
  specificity resolution in `agent_config::resolve`, and the native merge and
  launcher-owned paths in `crates/ah-agents/src/agent_config/native.rs` and
  each launcher.

## Key Integration Tests

SAC-M1 (`crates/ah-config-types/tests/agent_config_sac_m1.rs`):
`sac_m1_commands_merge_across_layers`,
`sac_m1_repo_permission_allow_needs_consent`,
`sac_m1_template_validation_errors`. The later milestones name theirs,
including the proposed SAC-M10 (configuration facet), SAC-M11 (promoted shared
concepts) and SAC-M12 (per-agent forms, agent-specific keys, native
pass-through).
