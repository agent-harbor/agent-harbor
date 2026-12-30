---
title: Shared Agent Configuration
status: proposed
last_updated: 2026-12-28
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode goosehints -->

# Shared Agent Configuration

> **Status:** ☐ Proposed, 2026-12-04. The configuration keys, their
> validation, merge and consent gate are implemented (SAC-M1); the translator
> framework, delivery, the launch report and commands are implemented
> (SAC-M2); the other concepts are reported `unsupported` until their
> milestones (SAC-M3 onwards). The implementation plan is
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

## Requirements

Stated by the operator on 2026-12-04: "most third party agents in agent harbor
support /slash commands, including user-defined slash commands that enter
prompt templates. Please conduct a survey to find some other shared
configuration concepts. For each such configuration concept, design and add
configuration values in agent harbor."

### SAC-REQ1: User-defined slash commands are declared once and work in every agent that has them

☐ Proposed. A user-defined slash command, a name that enters a prompt template
with the user's arguments, is declared once in Agent Harbor's configuration
and is available in every Agent Harbor–launched agent that supports
user-defined commands. Why: the operator uses many agents and wants one
definition of each command. Observed: a command `review` declared in user
configuration; in a session of each supporting agent launched by Agent Harbor,
typing `/review src/lib.rs` (or the agent's namespaced form of it, named in the
launch report) submits the template with `src/lib.rs` substituted.

### SAC-REQ2: Every configuration concept that third-party agents share has Agent Harbor configuration values

☐ Proposed. For every configuration concept that several supported agents
share, Agent Harbor has agent-neutral configuration values. The concepts are
those the survey of 2026-12-04 found (the [concept index](#concept-index)).
Why: the same reason as SAC-REQ1, for the rest of the agents' configuration.
Observed: each concept in the index has keys documented in this spec and in
[Configuration.md](../Configuration.md), and `ah config set` validates them
against the configuration schema.

### SAC-REQ3: The values take effect in the agents Agent Harbor launches

☐ Proposed (the manager's reading of the request, carried as the operator's
because configuration values that change no agent would not be what was
asked for; the operator may restate it). A value set under `agent-config`
changes the behaviour of every launched agent that can host it, in that
agent's native form. An agent that cannot host it is reported by name, with
the value and the reason. Observed: the launch report of a session lists each
value as delivered or unsupported, and a value reported delivered is in
effect in the agent (checked per concept by the tests the milestones name).

### SAC-REQ4: Agent-specific configuration concepts have Agent Harbor configuration values too

_Approved 2026-12-04 by ZK (SAC-REQ4 and its design)._ Stated by the operator on 2026-12-04, reviewing SAC-M1: "My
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

### SAC-REQ5: Which configuration values work in which agent version is recorded in the Agent Capability Model

_Approved 2026-12-04 by ZK (SAC-REQ5 and the configuration facet)._ Stated by the operator on 2026-12-04: "the information which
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

### SAC-REQ6: Every launched agent loads AGENTS.md, and Agent Harbor normalizes the agents' behaviour

_Approved 2026-12-13 by the operator._
Stated by the operator on 2026-12-13: "Agent harbor
should aim to normalize the behavior of all third-party agents by
configuring them to load AGENTS.md files, and potentially even by
implementing some of the other more advanced rules through clever use of our
proxy/shims/etc". Why: the same instructions and rules should govern every
agent the operator runs, whether or not the agent loads them by itself.
Observed: every launcher agent loads `AGENTS.md` in a session Agent Harbor
starts, whether or not it does natively. How Agent Harbor brings an agent
there through its proxy or shims is an [open design point](#open-design-points).

### SAC-REQ7: Agent Harbor supplies through its proxy only what the agent does not read and cannot be configured to read

Stated by the operator on 2026-12-16: "We can implement a lot of our rules through the
proxy. Similar to how we start `ah agent notifications`. of course, if the
third-party agent is reading it anyway or we can configure it to read it, we
shouldn't do it." Why: the agent's own mechanisms are the cheapest and least
surprising route, and the proxy is there for what they cannot do. Observed:
each value's launch-report line names the step that delivered it, in the
order native, configured, proxy, last resort; no value an agent reads
natively or through its configuration is delivered by the proxy, and the
system-prompt and first-turn steps are used only where no proxy step is
available ([Proxy-Delivery.md](Proxy-Delivery.md)).

### SAC-REQ8: The proxy turns on Antigravity CLI's rule flag

Stated by the operator on 2026-12-16, asked whether the
proxy should turn on, in the `listExperiments` answer it relays, the
Antigravity CLI experiment flag that gates its rule loading
(`ANTIGRAVITY_RULE_FLAG`, `crates/ah-domain-types/src/agent_config_delivery.rs`),
with Google's terms part of the question, the operator chose "Approve the
proxy flag". Why: Antigravity CLI loads no `AGENTS.md` and no rule unless
Google's `listExperiments` answer turns that flag on. Observed: an
Antigravity CLI session whose `listExperiments` answer has the flag off sends
the workspace's `AGENTS.md` in its first model request, and the session's
events name the edit ([Proxy-Delivery.md § Antigravity CLI's experiment flag](Proxy-Delivery.md#antigravity-clis-experiment-flag)).

### SAC-REQ9: The proxy delivers AGENTS.md, nested AGENTS.md and path-scoped rules; deny rules were not selected

Stated by the operator on 2026-12-16, asked which proxy or
shim ideas SAC-M16 should build now: the operator selected "Proxy system-prompt injection, Path-scoped rules, Nested
AGENTS.md on touch"; proxy or shim deny rules were offered and not selected.
The question said that each idea still gets a design for the operator's
approval before code. Under SAC-REQ10 (the
proxy only modifies responses), "proxy system-prompt injection" is realized
as the response-side read injection that serves as the general fallback
([Proxy-Delivery.md](Proxy-Delivery.md)). Why: these
are the concepts SAC-REQ6 names that agents lack and the proxy can supply
without rewriting what the agent sent. Observed: in an agent with no native
or configured route, the workspace's `AGENTS.md`, a nested `AGENTS.md` after
the agent touched its directory, and a path-scoped rule after a touch of a
matching path each reach the model; no `deny` rule is enforced by the proxy
or a shim, since deny rules were offered and not selected (open design
point 3).

### SAC-REQ10: The proxy intervenes only in LLM responses and delivers files as read tool calls

Stated by the operator on 2026-12-16: "Please note that the correct type of intervention at
the proxy level is only modifying the LLM responses before reaching the 3-rd
party agent. You should assume that the memory of the 3-party agent harness
is determined by the LLM responses that went to it and once it sees a
response, the proxy cannot modify the seen prefix. The proxy should prefer to
inject file read tool calls with correct paths instead of injecting the
contents of paths directly in the response. This is better because the path
becomes part of the agent context and if the LLM brain later decides to
modify the file, it knows which file to edit." Why: the agent's history is
the responses it received, so a request rewrite or a change to a seen
response puts the agent and the model out of step. Observed: for every Shared
Agent Configuration proxy delivery, the request bodies the provider receives
are byte-identical to the ones the agent sent, no response byte the agent
already received changes, and a delivered file reaches the model only as the
agent's own result of an injected read tool call naming the file's absolute
path.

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
([Agent-Specific.md](Agent-Specific.md), SAC-REQ4), and every other native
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

**Agent names.** `<agent>` here, in `model-tiers.<tier>.<agent>` and in every
`agents` list is the agent's configuration name, which follows the `-cli`
rule of [Agent-Specific.md § Agent names](Agent-Specific.md#agent-names): the
bare product name is the GUI application, `<name>-cli` the command-line
agent, `<name>-gui` and `<name>-app` alias the GUI, and the vendor's binary
name aliases the agent it launches. The names are `claude` (alias
`claude-code`), `codex`, `gemini`, `qwen`, `copilot`, `cursor-cli` (alias
`cursor-agent`), `opencode`, `amp`, `goose`, `grok`, `antigravity-cli` (alias
`agy`), `muse`, `zcode`, `minimax-code` (alias `mcode`), and the GUI
applications `cursor` (aliases `cursor-gui`, `cursor-app`) and `antigravity`
(aliases `antigravity-gui`, `antigravity-app`). They differ from the
launcher's on purpose: `ah <agent>` keeps the vendor binary's name, so
`ah cursor` runs the Cursor CLI and `ah agy` the Antigravity CLI, while in
configuration `cursor` is the Cursor GUI and `antigravity` the Antigravity
GUI; the Cursor CLI is `cursor-cli` or `cursor-agent`, the Antigravity CLI
`antigravity-cli` or `agy`. A name is matched exactly; an alias is read as
its agent's name, which the schema, the launch report and `--explain` show;
two spellings of one agent in one layer fail the layer. (SAC-M12, approval:
pending.)

For each agent and concept, the delivered value is chosen in two steps:

1. **Layers per key.** Each of the shared key, the per-agent key and the
   native leaf is resolved over the layers by the rules of this section.
2. **Specificity.** The native leaf, if set, wins; else the per-agent key;
   else the shared key. A more specific value set in any layer beats a less
   specific one set in a higher layer: a user-level
   `agents.codex.web-search = false` beats a repository's `web-search = true`
   for Codex, and the repository value still reaches every other agent.

The keys with a per-agent form are the section's keys that resolve per key:
`permissions`, `effort`, `env`, `context`, the behaviour switches, `ui`, and
the keys SAC-M11 promoted (`lsp` with `enabled` only). The named items
(`commands`, `rules`, `skills`, `mcp-servers`, `subagents`, `output-styles`,
`lsp.servers`), `hooks` and `instructions` are restricted to agents by their
`agents` field (a rule with `apply = "always"` is per-agent instructions),
and `model-tiers` is keyed by agent already.

Specificity replaces a key that resolves to one value. A list the layers
merge as a union (`permissions.allow`, `.ask`, `.deny`, `context.ignore`,
`additional-directories` and the four `agent-sandbox` lists) gains the
per-agent entries for that agent instead, so a narrowing set for every agent
(a `deny` rule, a denied path) cannot be lifted for one agent by a more
specific form; `env` is specific per variable. `permissions.strict` and
`agent-sandbox.strict` turned off by a repository or workspace layer's
per-agent form stay on when the shared form has them on, as within one form.

The launch report names the form that supplied each delivered value (a
per-agent value's line is keyed by the per-agent key, its layer column reads
`agents.<agent> (<layer>)` and names the shared value it shadowed; a native
leaf's reads `native (<layer>)`), and `ah config <key> --explain` lists a
shadowed shared value as shadowed for that agent, naming the per-agent key and
its layer. Security-critical keys keep their own rules in each form: a
monotonic key is monotonic within each form, compared with the strictest
value when no lower layer set that form, and the more specific form's value
still needs consent when a repository or workspace layer sets it. This
precedence is the manager's default, which the operator may revisit.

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
Extension whose item was shadowed: the Extension's item gets an `ignored`
line, "shadowed by the command of the same name from the user layer". Between
two Extensions, the one earlier in the task's resolution order wins, reported
the same way.

## Delivery: where translated artifacts go

Serves: SAC-REQ3.

A translated artifact is delivered through the first of these an agent offers,
in order:

1. **A launch argument or a session-owned file the launch names**: Claude
   Code's `--settings`, `--agents`, `--add-dir` and `--plugin-dir`, Codex's
   `-c` overrides, Grok's and Muse's `--agents`, an agent home directory the
   launcher already owns for the session (`CODEX_HOME`, `GROK_HOME`,
   `KIMI_CODE_HOME` and the like, when the launcher sets them). A file this
   rule delivers lives in a directory of the session's own,
   `$AH_HOME/agent-config/sessions/<unique>/`, which delivery creates and
   teardown removes whole.
2. **The agent's user-level location inside the session's own home**, when
   the session runs with an Agent Harbor-managed home or in a sandbox whose
   home is the session's. An Agent Harbor-managed home
   (`$AH_HOME/agents/<agent>`) is shared by that agent's concurrent Agent
   Harbor sessions, so a file already present there (another session's, or
   one the agent wrote) is never replaced: delivery moves on to rule 3, and
   reports `location-occupied` when no rule is left.
3. **A project-level location in the workspace**, only when that path is
   neither tracked nor present before the launch, and is excluded from version
   control for the session through the repository's `.git/info/exclude`. It is
   removed at teardown. The exclusion is a block of `/`-rooted patterns between
   two marker comments that carry a per-session id; teardown removes exactly
   that block, and deletes the exclude file only when delivery created it and
   it is empty again. A workspace that is not a git repository offers no rule-3
   location.

Delivery never rewrites or deletes a file the repository tracks or the user
created. This is the rule the Extensions translator already follows for
Claude Code's MCP servers
([Extensions.md § Per-Agent Translation](../Extensions.md#per-agent-translation)),
generalised to every piece. Every file is created exclusively (it must not
exist), a path that passes through a symbolic link below the delivery root is
refused (`location-unsafe`: a link could carry the write into the user's own
configuration or out of the workspace), and teardown removes only the files
delivery created and the directories it created that are empty again. These
rules hold when a file is written or removed, not only when delivery is
planned: delivery and teardown reach every file from the delivery
root without following a link, and the root must still be the directory
delivery planned for (for a root that delivery creates, the one it created).
A file with more than one hard link is neither rewritten nor removed, except
inside the session directory, which teardown removes as a whole without
following a link: there only that name goes, and the file's other names keep
it. A file that delivery rewrites is replaced as a whole, never written in
place, keeping only its read, write and execute permission bits; it is read
without following a link, and a symbolic link, anything but a regular file,
or a file the current user does not own is left untouched and reported.
Teardown removes a file delivery created only while it is still that file: a
different file under a delivered command or rule's name is left and reported,
while a created settings file or git exclude file that was since replaced by
a file of the user's keeps its contents with the session's part taken out,
because replacing these files is how they are normally saved.
The delivery root itself (the workspace, the session's home, the directory
that holds the session directory, or the one that holds the git directory) is
trusted only as far as the caller that supplies it: Agent Harbor's own
configuration and launch code provide it, never the workspace's content.

A remote executor (devcontainer, VM, cloud) delivers nothing yet: its launch
report lists every item that would have been delivered as `unsupported`
("delivery inside the executor is not implemented yet"), so a `required`
item fails such a launch.

When the only native location is the user's own home on a host where the
session shares that home (an unsandboxed local launch), Agent Harbor does
**not** write there: the piece is reported `unsupported` with reason
`no-session-private-location`, so configuration never leaks into the agent's
sessions that Agent Harbor did not launch.

The per-agent choice of delivery is a property of the launcher
(`ah-agents`); whether a value is delivered at all is the capability facet's
(below).

**GUI applications** (SAC-M9). A GUI launcher (`cursor`, `antigravity`)
delivers to the application's own launch arguments or user-level locations
(rules 1 and 2) only when the application instance runs with a home of the
session's own, or with the managed home below; otherwise it uses workspace
files under rule 3. For a GUI
application the home that counts is the one its process runs with, not the
one the launch names, so the launcher decides it
(`ah_agents::agent_config::delivery::launch_home`). Production launches reach
the user's own application, which runs with the user's own home and profile,
so they deliver by rule 3, and the launch report says why rule 2 is not used.
What an application cannot host, and what no run has measured, is not
delivered and is reported with the facet's reason. The locations each GUI
launcher uses are the launcher's (`command_sites` in
`crates/ah-agents/src/agent_config/commands.rs`, `rule_sites` in
`crates/ah-agents/src/agent_config/rules.rs`), and the releases they were
measured on are the facet's records
(`crates/ah-scenario-format/src/agent_question/config_facet.rs`,
`config_facet_records.rs`). A GUI launch's session lasts as long as the
application or the window it opened, and delivery's teardown follows it then.

The operator decided (2026-12-18, "Keep the user's app; rule 3 (recommended
for SAC-M9)") that production GUI launches keep the user's own application
and deliver by rule 3: a private home or profile starts the app signed out.
An opt-in managed home
([below](#an-opt-in-managed-home-for-the-gui-applications)) lets the user
choose rule 2 instead.

### An opt-in managed home for the GUI applications

[status:proposed] Planned by SAC-M17; this text awaits approval. The
operator proposed the opt-in on 2026-12-18, when keeping the user's
application for production launches: "I guess we can support the managed
home approach through an opt-in configuration flag in agent harbor". Its
design was reviewed on 2026-12-27. A managed home is not the Agent
Harbor-managed home of rule 2 (`$AH_HOME/agents/<agent>`), and the two share
no code: that one serves a CLI agent's concurrent sessions and holds no
login of the user's, while a managed home holds the login the user gave the
application and serves one session at a time.

**The setting.** `agent-config.agents.<agent>.managed-home` (bool, default
`false`) exists for the GUI applications only, `cursor` and `antigravity`,
under their aliases too
([Agent-Specific.md § Agent names](Agent-Specific.md#agent-names)). It is
honoured only from the `configured` tier: the system and user files, the
database layers and a workspace file at its enrolled revision
([Configuration.md § Security-critical keys and the monotonic policy floor](../Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)).
A value from any other layer is ignored and reported by
`ah config --explain-security`, and no consent admits it: a repository or
repo-user layer, a workspace file that is not enrolled, and the invoking
user's environment, managed file, `--config` and command-line overrides.
Neither a project nor an agent can therefore switch the setting on through
configuration. `--managed-home` turns it on for one launch of
`ah cursor-gui` or `ah antigravity`, under the guard below. A value from the
user's own files applies to every launch of that application, launches from
inside a session included. Under a third-party grant the setting is off and
`--managed-home` is refused.

**The home.** Each of the two applications has one managed home,
`<state directory>/managed-homes/<agent>/`, owner-only (mode 0700). The
state directory is the one that holds Agent Harbor's daemon database:
`$AH_HOME` when it is set, otherwise
`~/Library/Application Support/agent-harbor` on macOS and
`$XDG_DATA_HOME/agent-harbor` on Linux, with a development build's worktree
suffix. The managed home holds the application's home directory, its
profile and, for Cursor, its extensions.

The user creates it and signs in once:
[`ah agent-config managed-home sign-in <agent>`](../CLI/agent-config.md#ah-agent-config-managed-home)
creates the home and opens the application on it, and the user signs in
there. `ah agent-config managed-home remove <agent>` deletes it. Agent Harbor
never reads, copies or checks login data, in the managed home or in the
user's own application, and copies nothing from the user's application into
the managed home: sign-in lists the names of the user's Cursor extensions,
for the user to install by hand.

**What the two instances share.** On macOS an application writes its
preferences into its preferences domain, which is the user's whatever the
home, and its keychain items are the user's too. Where the application keeps
its login decides whether the managed home can hold a login of its own,
apart from the user's application. This is measured for each application
before its launch is built, and if the login lives in a keychain item the
user's application also uses, the design goes back to the operator before
anything signs in.

**Sandboxes cannot reach it.** No sandboxed session, one with
`--home-isolation isolated` included, can read or write a managed home.
`managed-homes` is one of the sensitive directories of a state directory,
which every sandbox backend hides with no exception for what a launch
grants: a read-write path or a working directory that names a path inside
`managed-homes/`, or a directory that contains it, does not reach it. The
macOS Seatbelt rules deny the path itself, so they cover what is created
after the sandbox starts. The Linux backend hides what exists when the
sandbox starts, so Agent Harbor creates `managed-homes/`, owner-only, before
it starts any sandbox, as it creates the connector proposals' directory.

**A launch with the setting on.** The launcher starts its own instance of
the application on the managed home, with the system keychain, and stops
that instance when the session ends (a GUI session lasts as long as the
window it opened). What the application reads from its home is delivered by
rule 2 into the managed home, and what it reads only from the workspace
(Cursor's rules) stays under rule 3. Item by item, rule 2 applies as
written, so a location already occupied in the managed home moves that item
to rule 3. One session uses a managed home at a time, and sign-in holds it
as a session does. The launch fails, and never falls back to the user's
application, when:

- `not-created`: the managed home does not exist yet (the user runs sign-in
  first);
- `busy`: another session, or a sign-in, uses it; the error names which;
- `own-instance-running`: the user's own instance of the application is
  running. Both instances would answer the application's preferences domain
  and its other launches (the Dock, a folder opened with `open`), so the
  managed instance runs only while the user's own instance is quit.

While a managed instance runs, a launch of that application with the
setting off is refused too (`managed-instance-running`), since its window
would open in the managed instance. The launch report's delivery line names
the managed home and the rules used. With the setting off it says that the
user's own application is used, and that rule 3 applies for that reason.

For Antigravity, a folder with no project may get one created in the
managed home's own project registry, so that a launch into a new folder
works there ([Antigravity-Launcher.md](../Antigravity-Launcher.md), open
question 12). The user's own `~/.gemini` is never written, and the question
stays open for the user's own application.

**Launches from inside a session.** An agent must not be able to switch the
managed home on for a launch it makes. Configuration cannot do it (the
setting, above). `--managed-home`, `sign-in` and `remove` are refused by the
`ah` client, before it does anything else, when standard input is not a
terminal or when the environment carries `AH_IN_AGENT_SESSION`. Every launch
sets that variable in its agent's environment; it is not among the variables
the launcher removes from an agent's environment, and the sandbox's
environment allow-list keeps it. A launch request to the daemon has no field
for the setting, so a sandboxed session's launches through the daemon
([Agent-Session-Supervision.md § 3.2](../Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions))
cannot ask for it.

This is a guard, not a boundary. It does not reach an agent of an
application instance that Agent Harbor did not start: a production launch
hands the window to the user's own running application, whose agents and
terminals carry no mark. An agent whose shell gives it a terminal passes the
terminal check, and an agent that runs unsandboxed as the user can remove
the variable, write the user's configuration file, or start the application
on the managed home without Agent Harbor. The boundary is the sandbox, which
hides the managed homes.

**Platforms.** macOS first. Linux and Windows are not designed: a launch
with the setting on is refused there (`unsupported-platform`).

## Capability facets and the launch report

Serves: SAC-REQ3, SAC-REQ5.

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
and the native name a command or subagent got (for example `/git:summary` in
Gemini CLI). It is printed by `ah <agent> --show-agent-config`, recorded with
the session, carried in the session's events, and shown by
`ah agent-config preview --agent <agent>` without launching anything.
Recording means the report, as the `--json` object of
[`ah agent-config preview`](../CLI/agent-config.md), is written to
`agent-config-report.json` in the session's recording directory
(`<recordings root>/<session id>/`, beside `recording.ahr` and the session's
`artifacts/`) and logged by the launcher. A launch that has a session event
channel (a task manager socket and a session id, as every task-manager-run
session does) sends it as one `info` `log` event whose tool execution id is
`ah-agent-config-report` and whose message is the report's text. That event
is sent before the agent starts, also when a `required` item fails the
launch. A direct launch with no such channel has the file and the log only.

Every local launch's report has at least one line,
`agent-config.instructions.agents-md`, naming how the workspace's
`AGENTS.md` reaches the agent: natively, through which delivery, or not at
all and why ([Instructions-and-Rules.md § `agents-md`](Instructions-and-Rules.md#agents-md)).
The default `agents-md = true` is planned for every launch, whether or not
any layer has an `agent-config` section or an Extension contributes a piece,
so a launch with neither still produces a report. A remote-executor launch
with neither is not planned, since delivery inside a remote executor is not
implemented. Serves SAC-REQ6 and SAC-REQ7; settled in
design review on 2026-12-27, with "measure first"; the principles are the operator's
statements of 2026-12-16 (SAC-REQ7 to 10); implemented by SAC-M16.

A line is `withheld` when it is a security-critical value waiting for consent
or refused under a third-party grant ([below](#security)), and `ignored` when
it is an item shadowed by one of the same name, an item whose `agents` list
excludes the launched agent, a value the section's rules ignore, or a layer
whose section did not validate. A concept whose emitter does not exist yet
reports each of its values `unsupported`, naming the milestone that adds it;
it is never silently dropped.

A `partial` or `unsupported` result never fails the launch; a value the user
marks `required = true` (any named item) fails it before the agent starts, with
the report.

## Security

Serves: SAC-REQ3, while keeping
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
SHA-256 of its text, the introducing scope and the real path of the folder that
gives the value):

| Value                                       | Consent key                              | Text hashed                                                                    |
| ------------------------------------------- | ---------------------------------------- | ------------------------------------------------------------------------------ |
| a hook entry                                | `agent-config.hooks.<id>`                | the entry, as canonical JSON; a `command` string with its interpreter in front |
| an `allow` rule                             | `agent-config.permissions.allow`         | the rule                                                                       |
| a looser `approval-mode`                    | `agent-config.permissions.approval-mode` | the mode                                                                       |
| one `env` variable                          | `agent-config.env.<NAME>`                | `NAME=value`                                                                   |
| an MCP server with `command` or `url`       | `agent-config.mcp-servers.<name>`        | the definition, as canonical JSON                                              |
| a command whose inline `prompt` uses `!{…}` | `agent-config.commands.<name>.prompt`    | the template                                                                   |
| an agent-specific SC key or native leaf     | its dotted key                           | the value, as canonical JSON                                                   |

A command whose `prompt-file` template uses `!{…}` is classified when the file
is read at launch, with the same key and the file's text. A value withheld for
consent is treated as absent, so a lower layer's definition of the same item
stays in effect. Consent does not reach every `env` variable: an agent may
refuse, consented or not, a repository or workspace value of a variable that
can make it or a tool it runs load code or settings, and ZCode does
([Zai-ZCode.md](../3rd-Party-Agents/Zai-ZCode.md)); the launch report lists
such a value `unsupported`, by name. A toggle `enabled = true` from a
repository or workspace layer
that restores a hook, an MCP server or a `!{…}` command a lower layer disabled
turns on what that layer turned off, so it needs consent too, with the key and
text of the definition it restores; until then the item stays removed. A toggle
counts as the value that it restores, also under a third-party grant. `deny` and
`ask` rules, a stricter `approval-mode` and
`strict = true` narrow, and apply from any layer without consent.

Consent is asked at launch: a launch that is interactive and has a terminal on
standard input and standard error shows each withheld value (its key,
introducing scope and text on one line, and the folder the consent holds for)
and records a yes in `HookConsentStore`, then translates again; a
non-interactive launch proceeds without the withheld values and its launch
report lists them `withheld`. `ah agent-config preview` asks nothing and
records nothing.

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

## Proxy delivery

Serves: SAC-REQ6 to SAC-REQ10.

What an agent neither reads by itself nor can be configured to read, Agent
Harbor's LLM API proxy supplies by editing the model's responses before the
agent receives them, never its requests:
[Proxy-Delivery.md](Proxy-Delivery.md). It covers the workspace's
`AGENTS.md` as the general fallback, a nested `AGENTS.md` once the agent
touches its directory, and a path-scoped rule once the agent touches a
matching path, each through a read tool call the proxy injects in the
agent's own read-tool form, and it turns on the Antigravity CLI experiment
flag that gates rule loading (`ANTIGRAVITY_RULE_FLAG`). The proxy enforces no
`deny` rule. Implemented: the flag edit (SAC-M16 phase 2b). Not implemented
yet: the injection of the workspace's `AGENTS.md` at session start (phase
2c), and the nested `AGENTS.md` and path-scoped rule triggers (phase 2d).

## Open design points

Each point below is a design no milestone implements; it needs the
operator's approval first. They answer SAC-REQ6's "implementing some of the
other more advanced rules through clever use of our proxy/shims"; a proxy
form of any of them is bound by SAC-REQ10 (responses only, never a request
or a seen response). Which agents each point concerns is read from their
configuration facet records (`RECORDS` in
`crates/ah-scenario-format/src/agent_question/config_facet_records.rs`;
`COMMAND_RECORDS` and `PERMISSION_RECORDS` in
`crates/ah-scenario-format/src/agent_question/config_facet.rs`), not listed
here.

1. `model-decision` and `manual` rules [status:open]. Few agents have them
   natively (the `model-decision` and `manual` features of their `rules`
   records); every other launcher agent reports them `unsupported`. A
   `model-decision` rule is what a skill is: text the model loads when its
   description matches. Delivering it as a skill whose description is the
   rule's `description` reaches every agent whose `skills` facet record is
   `supported`; a `manual` rule as a user-defined command that inserts its
   text reaches every agent with commands
   ([Commands.md § Native forms](Commands.md#native-forms)). It would take a
   measurement per agent that such a skill is loaded by its description
   alone, and the report naming the translated form. No proxy is needed. Not
   implemented; needs the operator's approval.
2. Hook events an agent lacks [status:open]. The events each agent lacks
   natively are those its `hooks` record lists `unsupported` or
   `unverified` ([Hooks.md § Native registration](Hooks.md#native-registration)).
   Sources outside the agent: `session-start` and `session-end` from the
   launcher, which starts and reaps the agent; `user-prompt-submit`, `stop`,
   `post-tool-use` and `post-tool-use-failure` observed by the proxy (a new
   user turn or tool result in a request, an end-of-turn stop in a
   response), without changing the request, so such a hook observes and
   cannot add context: context a hook would add could reach the model only
   as a file the proxy injects a read of, as in
   [Proxy-Delivery.md](Proxy-Delivery.md); `pre-tool-use` from the proxy
   holding a streamed tool call of a response the agent has not received
   until `ah agent-hook run` answers. A deny would withhold the call, which
   is the unbuilt deny enforcement of point 3. It would take the tool map of
   Proxy-Delivery.md, a hold that adds the hook's latency to the stream, and
   ordering after the agent's own hooks. Events the proxy emits are reported
   `partial` ("emulated by the proxy"). Not implemented; needs the operator's
   approval.
3. Deny rules where the agent has no native deny [status:open]. Offered to the
   operator on 2026-12-16 and not selected (SAC-REQ9). The agents concerned are those
   whose `permissions.deny` record is `unsupported`, `unverified`, or
   narrower than the neutral syntax
   ([Permissions.md § Native forms](Permissions.md#native-forms)). The two
   enforcers considered: the proxy withholding, from a response the agent
   has not received, a tool call whose arguments match a `deny` rule (a
   response edit, within SAC-REQ10), and the command-trace shim refusing
   the `open`, `exec` or `connect` the rule names (not a proxy intervention;
   a statically linked agent is outside its reach).
4. User-defined commands where the agent has none [status:open]. The agents
   concerned are those whose `commands` record is `unsupported` or
   `unverified` ([Commands.md § Native forms](Commands.md#native-forms)).
   Such an agent may send a typed `/<name> <args>` line to the model
   unexpanded. Expanding that line inside the request is a request rewrite,
   which SAC-REQ10 rules out. A response-side form: the command's template
   is written to a session-private file, and the response to a user turn
   that begins with a configured command's name gets an injected read of
   that file
   ([Proxy-Delivery.md § The read injection](Proxy-Delivery.md#the-read-injection)),
   so the model reads the template and the arguments it was typed with. The
   template's `$ARGUMENTS` stay unsubstituted in the file; the model applies
   the typed arguments itself, so the line is reported `partial`. Not
   implemented; needs the operator's approval.
5. An opt-in managed home for the GUI applications (SAC-M9) [status:proposed].
   An Agent Harbor setting, off by default, that launches the GUI application
   on a home Agent Harbor manages, which the user signs in to once, so that
   its launches deliver by rule 2 to that home instead of rule 3
   ([Delivery](#delivery-where-translated-artifacts-go)). Not built in SAC-M9.
   The operator (2026-12-18), on keeping the user's application: "I guess we
   can support the managed home approach through an opt-in configuration
   flag in agent harbor". Its design, reviewed on 2026-12-27, is proposed in
   [An opt-in managed home for the GUI applications](#an-opt-in-managed-home-for-the-gui-applications)
   and planned as SAC-M17; it awaits approval.

Taken up or withdrawn on 2026-12-16 (SAC-REQ7 to SAC-REQ10): Antigravity
CLI's rule flag, path-scoped rules and nested `AGENTS.md` on touch have a
design, settled in design review on 2026-12-27, in [Proxy-Delivery.md](Proxy-Delivery.md); putting `AGENTS.md` into
each request's system prompt is withdrawn, as a request rewrite. The proxy's
existing request-side edits for other suites (the monitor bootstrap's fold,
[Agent-Notification-Channel.md § Proxy first-response monitor bootstrap](../Agent-Notification-Channel.md#proxy-first-response-monitor-bootstrap))
predate SAC-REQ10 and are not changed by this suite.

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

SAC-M2 (translator framework, delivery, launch report, commands) is
implemented:

- `crates/ah-extensions/src/agent_config_pieces.rs`: the `[[commands]]`,
  `[[instructions]]`, `[[subagents]]` and `[[hooks]]` manifest pieces, their
  validation, and the reserved `agent-config` name;
- `crates/ah-agents/src/agent_config/`: the translator. `mod.rs` holds the
  inputs, item sources, shadowing, agent filters, file references, the
  `ConceptEmitter` trait and its registry `EMITTERS`; `delivery.rs` the three
  delivery rules, exclusive file creation, the `info/exclude` block and
  teardown; `report.rs` the launch report; `commands.rs` the template
  translator, the rendering of each native command form and its delivery
  locations; `pending.rs` reports every concept whose emitter does not exist
  yet. Each later concept
  adds its own module and replaces its `pending` entry in `EMITTERS`;
- `crates/ah-scenario-format/src/agent_question/config_facet.rs`: the
  configuration facet (SAC-REQ5) and its `commands` records, the only source
  of support, native form and dialect the translator, the launch report and
  `ah agent-config preview` read;
- `crates/ah-cli/src/agent_config_launch.rs`: planning with the consent
  store, consent at launch, `--show-agent-config`, the recorded report, the
  `required` refusal, delivery and its teardown guard, and
  `ah agent-config preview`; the launch calls it from
  `crates/ah-cli/src/agent/start.rs` (`apply_agent_config`), and Claude Code's
  adapter appends rule 1's `--add-dir` (`AgentLaunchConfig::agent_config_args`).

SAC-M4 (subagents and the neutral tool vocabulary) is implemented:

- `crates/ah-agents/src/agent_config/tools.rs`: the neutral tool
  vocabulary's one mapping per agent, shared by subagents, permission rules
  and hook matchers: the native tool names of each neutral tool or why there
  are none (`native_tool`), permission keys where they group tools
  (`permission_keys`), MCP tool spellings, the native-to-neutral reverse
  (`neutral_tool_for`), read-only switches, and a subagent's restriction under
  the never-wider rule (`ToolRequest`, `restrict`). The neutral names and
  their parser stay in `ah_config_types::agent_config::validate`, which the
  configuration validator needs;
- `crates/ah-agents/src/agent_config/subagents.rs`: the subagents emitter
  (each recorded definition form, the delivery locations and Claude Code's
  single `--agents` launch argument); `DeliveryPlanner::pass_arguments`
  delivers a rule-1 value carried inline by the launch;
- `crates/ah-agents/src/agent_config/model_tiers.rs`: the one model-tier
  resolver commands and subagents share (the configured `model-tiers` value,
  else ah-lib's world data, `ah-lib/world-data/providers/<provider>.toml`,
  limited to the agent version's built-in model catalog,
  `ah_scenario_format::agent_question::config_facet::model_catalog`; SAC-M14),
  and the report lines of the configured values, the world-data tier models
  used and the world-data copies refused, after every emitter ran;
- the configuration facet's `subagents` records, their `Subagent` native form
  (`SubagentFile` and `ToolRestriction`) and features, and the commands
  records' `subagent` feature (a command run in its subagent), in
  `SUBAGENT_RECORDS` beside `COMMAND_RECORDS`.

SAC-M6 (permission rules and the approval mode) is implemented, awaiting
approval:

- `crates/ah-agents/src/agent_config/permissions.rs`: the permissions
  emitter. It translates each `allow`, `ask` and `deny` rule into the form the
  facet records (Claude Code's process `--settings`, a Codex `.rules` file in
  the workspace, a Gemini CLI policy file named by `--policy`, OpenCode's
  `permission` object, Grok Build's `--deny`), never wider, marks a `deny` or
  `ask` that is enforced less than asked as a weakening (refused under
  `strict`), renders a supported `approval-mode` as the agent's own mode, and
  states the launcher's existing posture (`launcher_approval`, carried by
  `LaunchFacts::launcher_approval`, and `unattended_flag`). In an ACP stdio
  launch a form carried by a flag the agent's ACP command does not take is
  refused, as SAC-M7 refuses its session flags. The adapter receives what it merges into its own
  arguments and settings as `AgentLaunchConfig::agent_config_permissions`
  (`NativePermissions`); with no `approval-mode` it changes no launch flag;
- `tools.rs` gains `path_rule_key` (the key a path rule uses: Claude Code's
  `Edit(<glob>)` also governs `Write`);
- the configuration facet's `permissions.*` records, their
  `PermissionRules` native form (`PermissionRuleFile`) and rule features, in
  `PERMISSION_RECORDS` beside `SUBAGENT_RECORDS`.

SAC-M10 (the configuration facet, SAC-REQ5) is implemented, awaiting
approval: `crates/ah-scenario-format/src/agent_question/config_facet.rs` and
`config_facet_records.rs` beside it hold an entry for every launcher agent and
every key of the schema (`CONFIG_KEYS`), the upkeep check
(`config_facet_check_plan`, `config_facet_diff`) and its proposal; the
translator reads the facet through its target (`TargetAgent::facet`), and the
Extensions translator reads its skill and MCP facets from it
(`extension_piece_support`).

SAC-M7 (session settings) adds `crates/ah-agents/src/agent_config/session_settings.rs`
(the emitter: model and effort, `env`, context exclusion, the behaviour
switches and the user-scope `ui.theme`, `ui.notifications`,
`ui.status-line`), its facet records in
`crates/ah-scenario-format/src/agent_question/config_facet/session_settings.rs`
(the Session form; they replace SAC-M10's seeded entries of those agent and
key pairs, and the emitter reads them through `TargetAgent::facet`),
the launcher-owned variable table in
`crates/ah-config-types/src/agent_config/launcher_env.rs`, rule 1 without a
file in `delivery.rs` (launch arguments, process variables, the default
model), `keyed_files.rs` (session values merged key by key into a managed
home's settings file and put back at teardown; Copilot, Grok and Qwen
adapters merge them into their own rewrite of the file), and
`agent_config_args` in the Codex, Copilot, Grok,
Muse, Antigravity CLI and Amp adapters; the Claude adapter merges the
session's `--settings` document into its own
([Session-Settings.md § Delivery of session settings](Session-Settings.md#delivery-of-session-settings)).

SAC-M3 (instructions and scoped rules) is implemented, awaiting approval:
`crates/ah-agents/src/agent_config/instructions.rs` delivers the
instructions through the fallback chain of
[Instructions-and-Rules.md § Delivery](Instructions-and-Rules.md#delivery)
(the native file, the `lite` system prompt, the first user turn) and
translates `agents-md`; `rules.rs` beside it renders each rule form and folds
`always` rules into the instructions. Both read support, form and `apply`
values only from the configuration facet's `instructions`,
`instructions.agents-md` and `rules` records. The delivery plan carries the
system-prompt and first-turn text, which the launch hands to the agent
(`crates/ah-cli/src/agent_config_launch.rs`).

SAC-M5 (hooks and the `ah agent-hook run` shim) is implemented, awaiting
review and approval. Hooks are
registered for the agents whose `hooks` facet record delivers: Claude Code,
Codex CLI, Gemini CLI, Grok Build, Muse Code and OpenCode (measured), and
Qwen Code, Copilot CLI, Cursor CLI and Goose (documented); Amp, Antigravity
CLI and MiniMax Code are `unverified`, and ZCode has no session-private
location ([Hooks.md § Native registration](Hooks.md#native-registration)).
The implementation:

- `crates/ah-agents/src/agent_config/hooks/`: the hooks emitter (`mod.rs`),
  the session hook snapshot and its digest (`session.rs`), the per-agent
  native-to-neutral translation (`native.rs`, which reads tool names from
  `tools.rs`), the native registrations (`registration.rs`) and the shim as a
  library (`shim.rs`); the Claude Code, Codex CLI and Muse Code adapters merge
  a launch form after their own hooks (`AgentLaunchConfig::agent_config_hooks`);
- the configuration facet's `hooks` records (in `config_facet_records.rs`)
  and their `Hooks` native form (`HookRegistration`, `HookDialect`);
- `crates/ah-cli/src/agent_hook.rs`: `ah agent-hook run`, dispatched on the
  argv fast path (`crates/ah-cli/src/hook_fast_path.rs`).

SAC-M11 (the keys promoted from the agent-specific survey) is implemented,
awaiting approval: their schema, validation and monotonic or consent-gated
merge in `crates/ah-config-types/src/agent_config/` (six new
`SecurityCriticalKey` entries); their facet records and the Promoted form in
`crates/ah-scenario-format/src/agent_question/config_facet/promoted.rs`; and
one emitter module per concept in `crates/ah-agents/src/agent_config/`
(`session_behaviour.rs`, `tools_and_shell.rs`, `ui_promoted.rs`,
`agent_sandbox.rs`, `lsp.rs`, sharing `promoted_forms.rs`), which plan into the
session settings' outputs so each document and flag is delivered once. The
Grok, Muse, Codex, Antigravity CLI and Claude Code adapters apply the
launch-mode rule (no value set by the launch mode) and yield their own
sandbox flag to `agent-sandbox`
([Session-Settings.md § Delivery of session settings](Session-Settings.md#delivery-of-session-settings)).

SAC-M12 (per-agent forms, agent-specific keys, the native pass-through) is
implemented, awaiting approval:

- `crates/ah-config-types/src/agent_config/`: one table per agent in
  `schema.rs` (`AgentsTable`, each agent's struct refusing unknown keys, its
  per-agent forms declared once by `agent_table!`), the tables read as data
  with the agent-specific keys' classes, the deprecated aliases and the
  reserved names in `agents.rs`, the launcher-owned native paths in
  `launcher_owned.rs`, the per-agent forms resolved by the section's own
  resolver under the per-agent prefix and the specificity view
  `AgentConfigResolution::for_agent` in `resolve.rs`, and two
  `SecurityCriticalKey` entries (`AgentConfigNative`,
  `AgentConfigAgentSpecific`);
- `crates/ah-scenario-format/src/agent_question/config_facet/agent_specific.rs`:
  the facet records of the agent-specific keys, `native` and
  `native-files.<id>`;
- `crates/ah-agents/src/agent_config/agent_specific.rs` and `native.rs`: the
  emitters, planning into the session settings' outputs (a native leaf last,
  shadowing a shared value it overlaps), and `strip_launcher_owned` and
  `strip_launcher_owned_overrides`, which the Claude Code and Codex adapters
  apply to the session's settings and `-c` arguments;
  `plan_for_launch` plans every emitter against the agent's view and names
  each line's form.

## Key Integration Tests

SAC-M1 (`crates/ah-config-types/tests/agent_config_sac_m1.rs`):
`sac_m1_commands_merge_across_layers`,
`sac_m1_repo_permission_allow_needs_consent`,
`sac_m1_template_validation_errors`.

SAC-M2: `sac_m2_command_golden_per_agent`,
`sac_m2_unsupported_feature_reported_not_dropped` and
`sac_m2_configuration_shadows_an_extension_command`
(`crates/ah-agents/tests/agent_config_sac_m2.rs`, golden files in
`crates/ah-agents/tests/golden/agent_config/commands/`);
`sac_m2_delivery_never_touches_tracked_files`,
`sac_m2_unwrapped_launch_tears_down_its_delivery`,
`sac_m2_required_command_fails_launch` and
`sac_m2_preview_reports_without_writing`
(`crates/ah-cli/tests/agent_config_sac_m2.rs`).

SAC-M4: `sac_m4_tool_mapping_round_trip`,
`sac_m4_subagent_never_wider_than_requested`,
`sac_m4_model_tiers_resolve_per_agent`,
`sac_m4_shipped_model_tiers_resolve_for_subagents_and_commands`,
`sac_m4_subagent_fields_follow_the_facet` and
`sac_m4_subagent_golden_per_agent`
(`crates/ah-agents/tests/agent_config_sac_m4.rs`, golden files in
`crates/ah-agents/tests/golden/agent_config/subagents/`);
`sac_m4_subagent_reaches_the_launched_agent` and
`sac_m4_shipped_model_tiers_reach_the_launched_agent`
(`crates/ah-cli/tests/agent_config_sac_m4.rs`). The shipped tiers are world
data since SAC-M14, which retired `model-tiers.toml` and its
`shipped_model_tiers_are_the_lowest_layer` test.

SAC-M6: `sac_m6_unattended_launch_unchanged_without_config` and
`sac_m6_deny_rule_translated_per_agent`
(`crates/ah-agents/tests/agent_config_sac_m6.rs`, golden files in
`crates/ah-agents/tests/golden/agent_config/permissions/`);
`sac_m6_strict_weakening_fails_launch` and
`sac_m6_rules_and_mode_reach_the_launched_agent`
(`crates/ah-cli/tests/agent_config_sac_m6.rs`).

SAC-M7: `sac_m7_effort_mapping_per_agent`,
`sac_m7_env_refuses_launcher_owned_names`,
`sac_m7_commit_attribution_none_for_claude` and
`sac_m7_session_settings_golden_per_agent`
(`crates/ah-agents/tests/agent_config_sac_m7.rs`, golden files in
`crates/ah-agents/tests/golden/agent_config/session_settings/`), and the
launch-level `sac_m7_commit_attribution_none_for_claude`,
`sac_m7_gemini_session_settings_file_lives_with_the_session` and
`sac_m7_launch_refuses_a_launcher_owned_variable`
(`crates/ah-cli/tests/agent_config_sac_m7.rs`).

SAC-M5: `sac_m5_hook_registration_golden_per_agent`,
`sac_m5_host_home_never_receives_a_hook_file` and
`sac_m5_ah_hooks_still_run_first`
(`crates/ah-agents/tests/agent_config_sac_m5.rs`, golden files in
`crates/ah-agents/tests/golden/agent_config/hooks/`);
`sac_m5_pre_tool_use_deny_blocks_per_agent`,
`sac_m5_documented_payload_deny_per_agent` and
`sac_m5_repo_hook_requires_consent`
(`crates/ah-cli/tests/agent_config_sac_m5.rs`).

SAC-M10 (`crates/ah-agents/tests/agent_config_sac_m10.rs`):
`sac_m10_facet_entry_for_every_agent_and_concept`,
`sac_m10_translator_refuses_what_facet_does_not_support`,
`sac_m10_upkeep_facet_diff_for_synthetic_version` and
`sac_m10_unknown_version_reads_unverified`.

SAC-M3 (`crates/ah-agents/tests/agent_config_sac_m3.rs`, golden files in
`crates/ah-agents/tests/golden/agent_config/rules/`):
`sac_m3_rules_apply_mapping_per_agent`,
`sac_m3_agents_md_read_by_gemini_and_claude`,
`sac_m3_instructions_fall_back_to_the_first_turn` and
`sac_m3_agents_md_report_agrees_with_the_facet`.

SAC-M8 (`crates/ah-cli/tests/agent_config_sac_m8.rs`, run by
`just test-agent-config-e2e` against the agents installed on the host). The
matrix checks what each agent sends, not what a model answers. Each agent is
launched through `ah <agent>` in a private home and under its own session bus,
with dummy credentials only, never a real key, login or keyring. The
transparent request capture routes every host of the agent's provider model to
a local stand-in provider (`llm-api-proxy test-server` playing a scenario that,
on the command's turn, calls the agent's own file-reading tool on the file the
deny rule protects) and refuses every other outside connection of a process
its connect shim loads into (a statically linked agent, which the shim cannot
load into, reaches the stand-in only through its base-URL variables), and the
checks read the requests the agent sent from that capture's request log, which
keeps each request whole because the launch asks for request fixtures
([LLM-Request-Capture.md](../LLM-Request-Capture.md) LRC-REQ8), and from its
per-request `plaintext/` files, which a launch with request fixtures keeps,
for the requests the log does not record (Amp's thread socket, Cursor CLI's
Connect RPC turns). An agent that
will not start against the stand-in with dummy credentials is reported blocked
by name, with the error it showed. Muse Code's row is not run and is reported
blocked by name as partial, waiting on SAC-M15, which imports Muse's login
into Agent Harbor's credential vault (operator decision 2026-12-11); SAC-M8
does not wait for it. The tests are
`sac_m8_command_expands_in_real_agent`,
`sac_m8_launch_prompt_command_expands_in_real_agent` and
`sac_m8_launch_report_matches_effect`.

SAC-M16 (`crates/ah-cli/tests/agent_config_sac_m16.rs`, run by
`just test-agents-md-e2e` on SAC-M8's harness, `common/agent_config_matrix.rs`):
each installed launcher agent runs in a workspace with a root `AGENTS.md`, a
nested `pkg/AGENTS.md` and a user-level `AGENTS.md` in its private home, each
carrying a marker; the stand-in's turn reads `pkg/notes.txt`, so a marker is
classified as sent with the first turn, sent once the agent touched `pkg/`,
or never. `sac_m16_agents_md_reaches_every_launcher_agent` holds the root
marker to the first turn of every agent launched with no `agent-config`
section; `sac_m16_measures_native_agents_md_loading` holds every variant
(delivery off, started in `pkg/`, the plain user, `agents-md = true`, Claude
Code beside a `CLAUDE.md`, Antigravity CLI with its rule flag answered off)
to the measurement it records (`EXPECTED`), which the `instructions.agents-md`
facet records match
([Instructions-and-Rules.md § `agents-md`](Instructions-and-Rules.md#agents-md)).

SAC-M12: `sac_m12_agent_specific_key_validated` and
`sac_m12_repo_native_needs_consent`
(`crates/ah-config-types/tests/agent_config_sac_m12.rs`);
`sac_m12_per_agent_beats_shared_from_higher_layer`,
`sac_m12_native_leaf_for_shared_concept_this_agent_only`,
`sac_m12_native_launcher_owned_refused` and
`sac_m12_never_writes_user_config`
(`crates/ah-agents/tests/agent_config_sac_m12.rs`);
`sac_m12_explain_shows_shadowed_shared_value`,
`sac_m12_deprecated_alias_after_promotion` and
`sac_m12_agent_specific_value_in_effect`
(`crates/ah-cli/tests/agent_config_sac_m12.rs`).

The later milestones name theirs, including SAC-M11
(promoted shared concepts).
