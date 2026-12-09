---
title: Shared Agent Configuration — Permissions
status: proposed
last_updated: 2026-12-06
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode pushx weakenings -->

# Permission rules and approval mode

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3. Security-critical ([README § Security](README.md#security)).

Every surveyed agent decides, per tool call, whether to run it, ask the user,
or refuse, from allow / ask / deny rules and an approval mode. These keys set
those rules once.

They govern the **agent's own prompts**. They are not a security boundary:
Agent Harbor's sandbox ([Sandbox-Profiles.md](../Sandbox-Profiles.md)) is, and
whether Agent Harbor answers an agent's question for the user is
`manager.auto-answer`
([Agent-Question-Automation.md](../Agent-Question-Automation.md)). A rule that
allows what the sandbox forbids still fails in the sandbox.

## Keys

`agent-config.permissions`:

| Key             | Type                                                       | Meaning                                                                                                                                                                          |
| --------------- | ---------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `allow`         | array of rules                                             | Run without asking.                                                                                                                                                              |
| `ask`           | array of rules                                             | Always ask, even in a mode that would not.                                                                                                                                       |
| `deny`          | array of rules                                             | Refuse.                                                                                                                                                                          |
| `approval-mode` | `ask` \| `accept-edits` \| `plan` \| `auto` \| `never-ask` | The agent's mode for calls no rule matches. Absent: the launcher's choice (today, the unattended flag `ah` launches pass), unchanged ([below](#the-launchers-unattended-flags)). |
| `strict`        | bool, default `false`                                      | Fail the launch when a `deny` or `ask` rule cannot be expressed in the launched agent.                                                                                           |

Evaluation, in every agent: **deny, then ask, then allow**, then the mode.

### Rule syntax

`<tool>(<pattern>)` or a bare `<tool>`, with the neutral tool names of
[Subagents.md](Subagents.md#neutral-tool-names):

- `shell(git status)`, `shell(git push*)`: the command line, `*` a wildcard;
- `read(<glob>)`, `edit(<glob>)`, `write(<glob>)`: paths relative to the
  workspace root; `~/` and `//` (absolute) as in Claude Code;
- `web-fetch(domain:<host-glob>)`;
- `mcp:<server>` or `mcp:<server>:<tool>`.

### Merge and trust

Security-critical and **monotonic**: `deny` and `ask` are unions over every
layer; `allow` entries and an `approval-mode` looser than the inherited one
(`ask` < `plan` < `accept-edits` < `auto` < `never-ask`) apply only from
trusted scopes (system, org, team, user, CLI). A repository or workspace layer
may add `deny` and `ask` rules and choose a stricter mode freely; an `allow`
or a looser mode from it needs consent as described in the README. An
org or team pin can fix the whole table.

The inherited mode is the one in effect from the layers below. When no lower
layer sets one, a repository or workspace layer's mode is compared with `ask`,
so only `ask` applies without consent: the launcher's own choice is not known
when the configuration resolves, and today it is the loosest. `strict` follows
precedence among trusted layers; a repository or workspace layer may turn it on
but not off (its `false` over an inherited `true` is ignored and reported).

## Translation

Implemented by `crates/ah-agents/src/agent_config/permissions.rs` (SAC-M6),
which reads support, the rules form and the rule kinds it expresses from the
[configuration facet](README.md#capability-facets-and-the-launch-report)
and the native tool names from the one neutral tool mapping
([Subagents.md § Neutral tool names](Subagents.md#neutral-tool-names)).

**Never wider.** A native rule matches the same calls as the neutral rule,
more, or fewer:

- the same: delivered;
- more (Codex's prefix rule for `shell(git status)` also matches
  `git status --short`; Claude Code's `Edit(<glob>)` also governs the `Write`
  tool): an `allow` is `unsupported` ("never wider"); a `deny` or `ask` is
  delivered, `partial`, naming what else it refuses or asks about;
- fewer (Codex's prefix rule for `shell(git push*)` misses `git pushx`): an
  `allow` is delivered, `partial`; a `deny` or `ask` is delivered, `partial`,
  and marked a **weakening**.

A rule kind the facet does not record as working in the agent (a rule
feature `bare-tool`, `shell-pattern`, `path-pattern`, `web-fetch-domain`,
`mcp` that is `unsupported` or `unverified`) is `unsupported`, and for a
`deny` or `ask` rule a weakening. A rule on a tool the agent does not have
(Claude Code's `todo`) is delivered with nothing to govern. A weakening's
line begins `weakening:`. With `strict = true` every `deny` and `ask` line
is `required`, and a weakening one is `unsupported` and not delivered, so
the launch fails before the agent starts with the report, as an undelivered
`required` item does ([README § Capability facets and the launch
report](README.md#capability-facets-and-the-launch-report)).

**Native rules outside the launch.** Deny, then ask, then allow holds
whichever layer a rule comes from, the agent's own configuration included:
a native `allow` must not outrank a delivered `deny` or `ask`, and a
delivered `allow` must not outrank a native `deny` or `ask`. Where the agent
ranks or orders delivered rules together with its own, the delivery takes
the rank that keeps that order, and the report says where it cannot:

- **Gemini CLI** ranks every `--policy` rule in the user tier at
  `4 + priority/1000` (priority 0 to 999), and breaks a tie by the order the
  files load. The session's `deny` and `ask` rules take priority 999,
  `deny` first, in a file named before the user's own policies; its `allow`
  rules take priority 0 in a file named after them. So no user-tier rule
  outranks a delivered `deny` or `ask`, and every user-tier `deny` or `ask`
  outranks a delivered `allow`. The admin tier outranks every `--policy`
  rule whatever its priority: where the system policies directory holds a
  policy, or a settings file names `adminPolicyPaths`, each `deny` and `ask`
  is a weakening. A project's own `.gemini/policies` (the workspace tier)
  and an installed extension's `policies` (the extension tier) rank below a
  delivered `allow`: where one holds a `deny` or `ask_user` rule, each
  `allow` is `unsupported` ("never wider"). A delivered `ask` at priority
  999 outranks every native `deny` below it and would turn it into a
  question: where the user's own policies named again, a settings
  `tools.exclude` or `mcp.excluded`, or a project or extension policy may
  hold one, each `ask` is `unsupported` ("never wider") and a weakening.
  `--policy` also
  replaces the user tier Gemini would otherwise load: the settings'
  `policyPaths` (the union of the system defaults, user, trusted workspace
  and system settings' lists), else `~/.gemini/policies`. The user's own
  settings' `policyPaths` (of `GEMINI_CLI_HOME` when set) are named again
  between the two files, in their order and resolved as Gemini resolves
  them, and then `~/.gemini/policies` is not, as in Gemini. An entry that
  cannot be named exactly (one with a `$`, a comma or surrounding space),
  and a `policyPaths` in the workspace settings (read only in a trusted
  folder) or a system settings file (read only when secure), would be
  dropped: each `deny` and `ask` is then a weakening and each `allow`
  `unsupported`.
- **OpenCode** deep-merges each configuration layer's `permission` (a key
  keeps the place of the first layer that has it), appends each agent's own
  `permission`, and lets the last matching rule decide, so neither order
  can be guaranteed. Where any layer of the launch's OpenCode configuration
  may hold a `permission` (a global, custom, project, `.opencode`, managed
  or agent file that mentions one, `OPENCODE_PERMISSION`, a well-known
  remote configuration, or an active console organisation), each `allow`
  and `ask` is `unsupported` ("never wider": an `ask` could turn a native
  `deny` into a question), each `ask` and `deny` a weakening.
  An inherited `OPENCODE_CONFIG_CONTENT` with a `permission` of its own is
  never replaced: every rule is `unsupported`, and for a `deny` or `ask` a
  weakening.

Rules travel with the launch alone: in a launch argument, in the settings
document the launcher already passes for the process, in a file of the
session's own directory that a launch argument names (rule 1), or in an
excluded workspace file (rule 3). They are never written to an Agent
Harbor-managed home (rule 2): it is shared by the agent's concurrent
sessions, so an `allow` written there would widen sessions that never
configured it.

### The launcher's unattended flags

Each launcher already chooses how the agent approves calls: most pass the
agent's approve-everything flag (Claude Code and Antigravity CLI
`--dangerously-skip-permissions`, Codex
`--dangerously-bypass-approvals-and-sandbox`, Gemini CLI and Qwen Code
`--approval-mode yolo`, Copilot CLI `--allow-all-tools`, Amp
`--dangerously-allow-all`, Grok Build `--always-approve`, Muse
`--approval-mode never`, ZCode `--mode yolo`, MiniMax Code
`bypassPermissions`, Goose `GOOSE_MODE=auto`, Cursor CLI `approvalMode:
unrestricted`), OpenCode passes none, and a Claude Code launch with a tool
allow-list (`--allowed-tools`) passes its own refusing mode. An operator's
own bypass flag after `--` counts as the launcher's choice.

- **An absent `approval-mode` keeps today's launch exactly**: the launcher
  passes the flags it passed before SAC-M6, and only the rules are added.
- **A present `approval-mode`** that the facet records for the agent is
  passed as the agent's own mode and **replaces** the unattended flag (Claude
  Code `--permission-mode`, Gemini CLI `--approval-mode`); for OpenCode it is
  the catch-all permission `"*"` placed before the rules. OpenCode applies
  the configured permission after each agent's own rules (the plan agent's
  edit `deny`, the explore subagent's refused tools) and after the user's
  own OpenCode rules, and the last matching rule decides, so the catch-all
  overrides them too: `ask` is `partial` (it turns those refusals into
  questions), and `never-ask` (`"*": "allow"`) is `unsupported`, because it
  would allow what they deny ("never wider"). A mode the agent cannot take
  is `unsupported`, and the launcher's choice stays in effect.
- **An ACP stdio launch** passes only the flags the facet records for the
  agent's ACP command (SAC-M7): a rule or mode carried by another flag
  (Claude Code's `--settings` and `--permission-mode`, Gemini CLI's
  `--policy` and `--approval-mode`, Grok Build's `--deny`) is `unsupported`
  there, and for a `deny` or `ask` rule a weakening.
- **A tool allow-list launch** ignores `approval-mode` and `allow` rules
  (reported `ignored`): the list decides which calls run, and either would
  widen it. `deny` and `ask` rules still apply.
- **Rules under the unattended flag.** The facet records, per agent and
  list, whether a rule holds while the agent runs under its unattended flag
  (the rule feature `unattended`). Where the flag is in effect (no mode
  configured, or `never-ask`) and a `deny` or `ask` rule does not hold under
  it, the rule is a weakening.

## Native forms

A dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record: measured on
nixos-ci-bare-003 on 2026-12-06 (each agent with a session-private home and
its model endpoint pointed at a local capture server scripted to request the
tool call; the plan's SAC-M6 Implementation Details), unless the Facet column
says `unverified`.

| Agent           | Rules                                                                                                                                                                                                                                                                               | Modes (`ask`/`accept-edits`/`plan`/`auto`/`never-ask`)                                                           | Facet                                                                                                                                                                                                                                                                                                                                                             |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code     | `permissions.{allow,ask,deny}` in the process's `--settings` (`Bash(<glob>)`, `Read(<glob>)`, `Edit(<glob>)` for `edit` and `write` paths, bare tool names, `mcp__s`, `mcp__s__t`)                                                                                                  | `--permission-mode` `manual`/`acceptEdits`/`plan`/`auto`/`bypassPermissions` (2.1.322 no longer lists `default`) | 2.1.322: rules `supported`, `deny` and `ask` hold under `--dangerously-skip-permissions`; `web-fetch` domains unverified; modes `ask` and `never-ask` supported, the others unverified                                                                                                                                                                            |
| Codex CLI       | `prefix_rule(pattern=[…], decision="allow"/"prompt"/"forbidden")` in the workspace's `.codex/rules/agent-harbor.rules` (rule 3); shell rules only                                                                                                                                   | `on-request`/—/—/`approvals_reviewer=auto_review`/`never`                                                        | 0.167.1: `deny` supported (holds under the bypass flag); `ask` supported, refused instead of asked under approval `never`; `allow` unverified (`codex exec` never asks); modes unverified                                                                                                                                                                         |
| Gemini CLI      | a policy file of `deny` and `ask_user` rules at priority 999 (`[[rule]] toolName`, `commandRegex`, `decision`, `priority`) named with `--policy` before the user's own policies (`policyPaths`, else `~/.gemini/policies`), and one of `allow` rules at priority 0 named after them | `--approval-mode` `default`/`auto_edit`/`plan`/—/`yolo`                                                          | 0.68.0: bare-tool and shell rules supported, `deny` and `ask` hold under `yolo`; path, MCP and domain rules unverified; modes `ask` and `never-ask` supported; an admin-tier policy outranks `deny` and `ask`, and an `ask` above a native `deny` is unsupported ([Native rules outside the launch](#translation))                                                |
| Qwen Code       | `permissions.{allow,ask,deny}` (Claude syntax) in the session's settings                                                                                                                                                                                                            | `default`/`auto-edit`/`plan`/`auto`/`yolo`                                                                       | unverified: not installed on the measuring host                                                                                                                                                                                                                                                                                                                   |
| Copilot CLI     | `--deny-tool <kind>(<argument>)` launch arguments (`shell(git:*)`, `read(...)`, `write(...)`, `url(...)`, `<server>(tool)`); `--allow-tool` for allow rules; `ask` unsupported                                                                                                      | `defaultPermissionMode` manual/assisted/allow-all; `plan` via `defaultMode`                                      | 1.0.105 (measured in SAC-M8): `deny` of the path rule `read(**/<file name>)` supported and holds under `--allow-all-tools`; other path globs, `write` paths, shell, bare-tool, MCP and domain rules unverified (not measured; a `deny` of them is a weakening); `allow` unverified (every launch passes `--allow-all-tools`); `ask` unsupported; modes unverified |
| Cursor CLI      | `permissions.{allow,deny}` in the session's `cli-config.json` (`Shell(...)`, `Read(...)`, `Write(...)`)                                                                                                                                                                             | `allowlist`/—/`--mode plan`/`--auto-review`/`--yolo`                                                             | unverified: its agent stream is protobuf and no capture server for it was available                                                                                                                                                                                                                                                                               |
| OpenCode        | the `permission` object of `OPENCODE_CONFIG_CONTENT` (`"bash": {"<glob>": "deny"}`, `"edit": "ask"`), the last matching rule deciding, so `allow`, `ask` and `deny` rules are written in that order; merged after the native configuration's by key                                 | the catch-all `"*"`: `ask`/—/—/—/—; `--auto` is not used                                                         | 1.19.5: bare-tool and shell rules supported; path, MCP and domain rules unverified; mode `ask` partial, `never-ask` unsupported ([above](#the-launchers-unattended-flags)); with a native `permission`, `allow` and `ask` unsupported, `deny` and `ask` weakenings ([Native rules outside the launch](#translation))                                              |
| Amp             | `amp.permissions` in the session's settings (`tool`, `matches`, `action`)                                                                                                                                                                                                           | —/—/—/—/`amp.dangerouslyAllowAll`                                                                                | unverified: a run needs a logged-in Amp                                                                                                                                                                                                                                                                                                                           |
| Goose           | `permission.yaml` in the session's config dir (`always_allow`/`ask_before`/`never_allow`, per tool, no patterns)                                                                                                                                                                    | `approve`/—/—/`smart_approve`/`auto`                                                                             | unverified: not installed on the measuring host                                                                                                                                                                                                                                                                                                                   |
| Grok Build      | `--deny <rule>` (`Bash(<glob>)`); `--allow`; no ask rule                                                                                                                                                                                                                            | `--permission-mode` `default`/`acceptEdits`/`plan`/`auto`/`bypassPermissions`                                    | 1.0.77: `deny` shell rules supported (hold under `--always-approve`); `allow` unverified (a headless run asks nothing); `ask` unsupported; modes unverified                                                                                                                                                                                                       |
| Antigravity CLI | `permissions.{allow,ask,deny}` in `--settings` JSON (`command(...)`, `read_file(...)`, `write_file(...)`, `read_url(...)`)                                                                                                                                                          | `request-review`/`accept-edits`/`plan`/`auto`/`always-proceed`                                                   | unverified: a run needs an HTTPS model endpoint, and every launch passes `--dangerously-skip-permissions`                                                                                                                                                                                                                                                         |
| ZCode           | `permission.disallowedTools` and allow rules; patterns `unverified`                                                                                                                                                                                                                 | `guarded`/`edit`/`plan`/`build`/`yolo`                                                                           | unverified: not probed (running ZCode may open its desktop application)                                                                                                                                                                                                                                                                                           |
| Muse            | `unverified` rules                                                                                                                                                                                                                                                                  | `--approval-mode untrusted`/—/—/`--permission-profile :auto-review`/`never`                                      | unverified: Muse documents named permission profiles, not rules                                                                                                                                                                                                                                                                                                   |
| MiniMax Code    | none documented                                                                                                                                                                                                                                                                     | `default`/—/—/`auto`/`bypassPermissions`                                                                         | unverified: MiniMax Code 0.7.6 keeps tool-name approval rules internally but documents no settings form for them                                                                                                                                                                                                                                                  |

A rule an agent cannot express is reported `unsupported` for that agent. If it
is a `deny` or `ask` rule, the launch report marks the gap as a weakening,
and with `agent-config.permissions.strict = true` the launch fails instead.
