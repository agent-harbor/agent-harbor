---
title: Shared Agent Configuration — The Agent's Own Sandbox
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode readwrite devbox seatbelt -->

# The agent's own sandbox

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2, SAC-AREQ3 and SAC-AREQ4. Security-critical and monotonic
> ([README § Security](README.md#security)).

Ten of the surveyed agents can confine their own shell tool: an OS sandbox
that limits which paths it writes and which hosts it reaches
([survey](../../docs/research/Agent-Configuration-Survey-2026-12/Agent-Specific-Concepts.md)).
`agent-config.agent-sandbox` sets that once; `agent-config.agents.<agent>.agent-sandbox`
sets it for one agent ([README § Per-agent forms and precedence](README.md#per-agent-forms-and-precedence)).

It is the agent's containment, not Agent Harbor's. Agent Harbor's sandbox
([Sandbox-Profiles.md](../Sandbox-Profiles.md)) is the security boundary of a
session; the agent's sandbox runs inside it and can only narrow it. With the
table absent, each launcher keeps its current choice, which turns the agent's
sandbox off where Agent Harbor confines the session (Antigravity, Cursor,
Muse). A sandbox nested in Agent Harbor's is `unverified` per agent and host
platform until measured, because two sandboxes of the same kind (two
Seatbelt profiles, two user namespaces) may refuse to nest.

## Keys

`agent-config.agent-sandbox`:

| Key                | Type                                              | Meaning                                                                           |
| ------------------ | ------------------------------------------------- | --------------------------------------------------------------------------------- |
| `enabled`          | bool                                              | The agent confines its shell tool.                                                |
| `filesystem`       | `read-only` \| `workspace-write` \| `full-access` | Where sandboxed commands may write. Default `workspace-write`.                    |
| `writable-paths`   | array of paths                                    | Writable beyond the workspace.                                                    |
| `denied-paths`     | array of globs                                    | Neither readable nor writable.                                                    |
| `network`          | `off` \| `allow-list` \| `on`                     | Egress of sandboxed commands. Default `off`.                                      |
| `allowed-domains`  | array of host globs                               | Reachable with `network = "allow-list"`.                                          |
| `denied-domains`   | array of host globs                               | Never reachable.                                                                  |
| `auto-allow-shell` | bool                                              | While sandboxed, shell commands run without the agent asking.                     |
| `strict`           | bool, default `false`                             | Fail the launch when a narrowing field cannot be expressed in the launched agent. |

Strictness, used by the merge: `enabled = true` over `false`; `read-only` <
`workspace-write` < `full-access`; `off` < `allow-list` < `on`; fewer
writable paths and allowed domains; more denied paths and domains;
`auto-allow-shell = false` over `true`.

## Merge and trust

Security-critical and **monotonic**, as
[Permissions.md § Merge and trust](Permissions.md#merge-and-trust) is: a field
value that is stricter than the inherited one applies from any layer; a looser
one applies from a repository or workspace layer only with the user's consent,
keyed `agent-config.agent-sandbox.<field>`; under a third-party grant it is
refused. Every list is a union over layers (SAC-M11, approval: pending):
`denied-paths` and `denied-domains` from any layer, `writable-paths` and
`allowed-domains` from a repository or workspace layer each with consent per
entry. When no lower layer sets a field, a repository value is compared with
the strictest value. `strict = false` from a repository or workspace layer
cannot turn off a lower layer's `strict = true`: it is reported `ignored`.

## Translation

A field an agent cannot express is delivered as the nearest value that is no
looser (an `allow-list` network becomes `off`), reported
`partial(<field> → <value>)`. When only a looser value exists, the field is
reported as a **weakening**, and with `strict = true` the launch fails.

## Native forms

A dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report),
measured on 2026-12-07 against the installed agents ([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md#agent-sandbox); SAC-M11, approval:
pending). Qwen Code is not installed (documentation facts); ZCode is never run
(`unverified`). Each field is a feature of the agent's `agent-sandbox` record.

| Agent           | `enabled`, `filesystem`                                                                                                                                                  | Paths                                                                                                                                                                                     | Network                                                                                                                                                                                                  | `auto-allow-shell`                      |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| Claude Code     | `sandbox.enabled`, with `allowUnsandboxedCommands: false`; no `read-only` mode (a weakening) or `full-access` mode                                                       | `sandbox.filesystem.allowWrite`, `denyRead` and `denyWrite`                                                                                                                               | `sandbox.network.allowedDomains`, `deniedDomains`; `off` and `allow-list` set `strictAllowlist: true` (else an unlisted host prompts); `on` → `allowedDomains: ["*"]`                                    | `sandbox.autoAllowBashIfSandboxed`      |
| Codex CLI       | `--sandbox read-only` \| `workspace-write`; `enabled = false` or `full-access` → `danger-full-access` (the launcher's own sandbox flag yields)                           | `sandbox_workspace_write.writable_roots`; `denied-paths` → a `[permissions.agent-harbor]` profile (`-c default_permissions="agent-harbor"`), a relative glob under `":workspace_roots"`   | `sandbox_workspace_write.network_access`; `allow-list` → off (`partial`: whether a profile's domain table denies unlisted hosts was not established); `denied-domains` → the profile's `network.domains` | unsupported                             |
| Gemini CLI      | `tools.sandbox` (Seatbelt on macOS, else Docker or Podman); `filesystem` unsupported                                                                                     | `tools.sandboxAllowedPaths`; denied paths unsupported                                                                                                                                     | `tools.sandboxNetworkAccess`; `allow-list` → `off`                                                                                                                                                       | unsupported                             |
| Qwen Code       | `tools.sandbox`; `tools.executionSandbox.filesystem` (`read-only` \| `workspace-write`)                                                                                  | unsupported                                                                                                                                                                               | `tools.executionSandbox.network` (`closed` \| `open`); `allow-list` → `closed`                                                                                                                           | unsupported                             |
| Copilot CLI     | `sandbox.enabled` in `$COPILOT_HOME/settings.json`; `read-only` → the workspace in `readonlyPaths`                                                                       | `sandbox.userPolicy.filesystem.{readwritePaths,deniedPaths}`                                                                                                                              | `sandbox.userPolicy.network.{allowOutbound,allowedHosts,blockedHosts}`                                                                                                                                   | unsupported                             |
| Cursor CLI      | `--sandbox enabled\|disabled`; `~/.cursor/sandbox.json` `type` (`workspace_readonly` \| `workspace_readwrite` \| `insecure_none`)                                        | `sandbox.json` `additionalReadwritePaths`; denied paths unsupported                                                                                                                       | unsupported: the launcher sets `sandbox.networkAccess = allow_all` itself; `denied-domains` → `sandbox.json` `networkPolicy.deny`                                                                        | unsupported                             |
| Antigravity CLI | `--sandbox=<bool>` (replaces the launcher's `--sandbox=false`)                                                                                                           | `write_file(...)` allow rules: `unverified` (their text is checked only after login)                                                                                                      | `read_url(...)` allow rules: `unverified`                                                                                                                                                                | `toolPermission = "proceed-in-sandbox"` |
| Grok Build      | `[sandbox] profile` `read-only` \| `workspace` \| `off`                                                                                                                  | a generated `$GROK_HOME/sandbox.toml` profile extending that one: `read_write` (literal directories only, a glob is skipped), `deny` (on Linux a glob covers the files present at launch) | `restrict_network` in that profile, `partial`: Linux child processes only, a no-op on macOS; domain lists unsupported                                                                                    | `[sandbox] auto_allow_bash`             |
| Muse            | `--disable-sandbox` when `false`; on: an explicit `--sandbox-network` (the launcher then passes no `--disable-sandbox`); `read-only` → `--permission-profile :read-only` | unsupported                                                                                                                                                                               | `--sandbox-network restricted` \| `enabled`; `allow-list` → `restricted`                                                                                                                                 | unsupported                             |
| MiniMax Code    | `sandbox.enabled`, `sandbox.filesystem.policy.mode` (`read_only` \| `workspace_write` \| `full_access`)                                                                  | `sandbox.filesystem.denyRead`, `denyWrite`; no writable paths                                                                                                                             | `sandbox.network.policy.mode` (`deny` \| `allow_all`), `sandbox.network.deniedDomains`; no allowed domains                                                                                               | unsupported                             |

MiniMax Code's runtime settings have no known session-private location, so
its fields are `unsupported` at launch with that reason. `unsupported` for the
whole table: OpenCode, Amp, Goose, Kimi Code; ZCode is `unverified`. Crush's
dangerous-command list and Kimi's guard are not sandboxes
([Session-Settings.md § Tools and shell](Session-Settings.md#tools-and-shell)).

Every field gets its own launch-report line. A narrowing field the agent
cannot express (a denied path in Gemini CLI, `read-only` in Claude Code) is a
weakening: `unsupported` with that word, and with `strict = true` the line is
required, so the launch fails. A field that only loosens (a writable path, an
allowed domain, `enabled = false`, `full-access`) and has no form leaves the
agent stricter than asked: `unsupported`, never a weakening.

## Example

```toml
[agent-config.agent-sandbox]
enabled = true
filesystem = "workspace-write"
network = "allow-list"
allowed-domains = ["crates.io", "*.github.com"]
denied-paths = ["**/.env"]
```

Delivered to Claude Code as `sandbox.*` in its `--settings`; to Codex as
`--sandbox workspace-write` and a `[permissions.agent-harbor]` profile; to
Gemini CLI as `partial(network allow-list → off)`.
