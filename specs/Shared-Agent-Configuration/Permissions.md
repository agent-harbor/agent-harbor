---
title: Shared Agent Configuration — Permissions
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode -->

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

| Key             | Type                                                       | Meaning                                                                                                                    |
| --------------- | ---------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `allow`         | array of rules                                             | Run without asking.                                                                                                        |
| `ask`           | array of rules                                             | Always ask, even in a mode that would not.                                                                                 |
| `deny`          | array of rules                                             | Refuse.                                                                                                                    |
| `approval-mode` | `ask` \| `accept-edits` \| `plan` \| `auto` \| `never-ask` | The agent's mode for calls no rule matches. Absent: the launcher's choice (today, the unattended flag `ah` launches pass). |
| `strict`        | bool, default `false`                                      | Fail the launch when a `deny` or `ask` rule cannot be expressed in the launched agent.                                     |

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

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

| Agent           | Rules                                                                                                                      | Modes (`ask`/`accept-edits`/`plan`/`auto`/`never-ask`)                                           |
| --------------- | -------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Claude Code     | `permissions.{allow,ask,deny}` in `--settings` (`Bash(...)`, `Read(...)`, `mcp__s__t`)                                     | `default`/`acceptEdits`/`plan`/`auto`/`bypassPermissions`                                        |
| Codex CLI       | `rules/agent-harbor.rules` (Starlark `prefix_rule`) in `$CODEX_HOME` for `shell`; other tools `partial`                    | `on-request`/—/—/`approvals_reviewer=auto_review`/`never`; `accept-edits` and `plan` unsupported |
| Gemini CLI      | a policy file in the session's `~/.gemini/policies/` (`[[rule]] toolName, commandPrefix, decision`)                        | `default`/`auto_edit`/`plan`/—/`yolo`                                                            |
| Qwen Code       | `permissions.{allow,ask,deny}` (Claude syntax) in the session's settings                                                   | `default`/`auto-edit`/`plan`/`auto`/`yolo`                                                       |
| Copilot CLI     | `--allow-tool` / `--deny-tool` (`shell(git:*)`, `read(...)`, `write(...)`, `url(...)`); `ask` unsupported                  | `defaultPermissionMode` manual/assisted/allow-all; `plan` via `defaultMode`                      |
| Cursor CLI      | `permissions.{allow,deny}` in the session's `cli-config.json` (`Shell(...)`, `Read(...)`, `Write(...)`)                    | `allowlist`/—/`--mode plan`/`--auto-review`/`--yolo`                                             |
| OpenCode        | `permissions: [{action, resource, effect}]` in the session's config                                                        | `ask`/—/`plan` agent/—/`--auto`                                                                  |
| Amp             | `amp.permissions` in the session's settings (`tool`, `matches`, `action`)                                                  | —/—/—/—/`amp.dangerouslyAllowAll`                                                                |
| Goose           | `permission.yaml` in the session's config dir (`always_allow`/`ask_before`/`never_allow`, per tool, no patterns)           | `approve`/—/—/`smart_approve`/`auto`                                                             |
| Grok Build      | `--allow` / `--deny` and rules (`Read(glob)`, `Bash(...)`)                                                                 | `default`/`acceptEdits`/`plan`/`auto`/`bypassPermissions`                                        |
| Antigravity CLI | `permissions.{allow,ask,deny}` in `--settings` JSON (`command(...)`, `read_file(...)`, `write_file(...)`, `read_url(...)`) | `request-review`/`accept-edits`/`plan`/`auto`/`always-proceed`                                   |
| ZCode           | `permission.disallowedTools` and allow rules; patterns `unverified`                                                        | `guarded`/`edit`/`plan`/`build`/`yolo`                                                           |
| Muse            | `unverified` rules                                                                                                         | `--approval-mode untrusted`/—/—/`--permission-profile :auto-review`/`never`                      |
| MiniMax Code    | none documented                                                                                                            | `default`/—/—/`auto`/`bypassPermissions`                                                         |

A rule an agent cannot express is reported `unsupported` for that agent. If it
is a `deny` or `ask` rule, the launch report marks the gap as a weakening,
and with `agent-config.permissions.strict = true` the launch fails instead.
