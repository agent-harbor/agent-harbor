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
refused. `denied-paths` and `denied-domains` are unions over layers;
`writable-paths` and `allowed-domains` from a repository or workspace layer
need consent per entry. When no lower layer sets a field, a repository value
is compared with the strictest value.

## Translation

A field an agent cannot express is delivered as the nearest value that is no
looser (an `allow-list` network becomes `off`), reported
`partial(<field> → <value>)`. When only a looser value exists, the field is
reported as a **weakening**, and with `strict = true` the launch fails.

## Native forms

A dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report):
the survey's documentation and source, 2026-12-04, unmeasured, so every row is
`unverified` until the implementing milestone measures it and records it in
the facet.

| Agent           | `enabled`, `filesystem`                                                                                  | Paths                                                                                                                   | Network                                                                                       | `auto-allow-shell`                      |
| --------------- | -------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- | --------------------------------------- |
| Claude Code     | `sandbox.enabled`, with `allowUnsandboxedCommands: false`; `read-only` → `partial`                       | `sandbox.filesystem.allowWrite`, `denyRead` and `denyWrite`                                                             | `sandbox.network.allowedDomains`, `deniedDomains`; `on` → `allowedDomains: ["*"]`             | `sandbox.autoAllowBashIfSandboxed`      |
| Codex CLI       | `--sandbox read-only` \| `workspace-write`; `enabled = false` or `full-access` → `danger-full-access`    | `sandbox_workspace_write.writable_roots`; `denied-paths` → a `[permissions.agent-harbor]` profile (`filesystem` `deny`) | `sandbox_workspace_write.network_access`; domain lists → the same profile's `network.domains` | unsupported                             |
| Gemini CLI      | `tools.sandbox` (Seatbelt on macOS, else Docker or Podman); `filesystem` unsupported                     | `tools.sandboxAllowedPaths`                                                                                             | `tools.sandboxNetworkAccess`; `allow-list` → `off`                                            | unsupported                             |
| Qwen Code       | `tools.sandbox`; `tools.executionSandbox.filesystem` (`read-only` \| `workspace-write`)                  | unsupported                                                                                                             | `tools.executionSandbox.network` (`closed` \| `open`); `allow-list` → `closed`                | unsupported                             |
| Copilot CLI     | `sandbox.enabled`                                                                                        | `sandbox.userPolicy.filesystem.{readwritePaths,deniedPaths}`; `read-only` → `readonlyPaths`                             | `sandbox.userPolicy.network.{allowOutbound,allowedHosts,blockedHosts}`                        | unsupported                             |
| Cursor CLI      | `sandbox.mode`; `sandbox.json` `type` (`workspace_readonly` \| `workspace_readwrite` \| `insecure_none`) | `sandbox.json` `additionalReadwritePaths`                                                                               | `sandbox.networkAccess`, `sandbox.networkAllowlist`; `sandbox.json` `networkPolicy.deny`      | unsupported                             |
| Antigravity CLI | `enableTerminalSandbox`                                                                                  | `write_file(...)` allow rules become mounts                                                                             | `read_url(...)` allow rules extend the egress allow-list; `on` unsupported                    | `toolPermission = "proceed-in-sandbox"` |
| Grok Build      | `[sandbox] profile` `read-only` \| `workspace` \| `off`                                                  | `denied-paths` → a generated `sandbox.toml` profile extending that one, with `deny`                                     | `restrict_network` in that profile; domain lists unsupported                                  | `[sandbox] auto_allow_bash`             |
| Muse            | `--disable-sandbox` when `false`; `read-only` → `--permission-profile :read-only`                        | unsupported                                                                                                             | `--sandbox-network restricted` \| `enabled`; `allow-list` → `proxy-only` (`unverified`)       | unsupported                             |
| MiniMax Code    | `sandbox.enabled`, `sandbox.filesystem.policy.mode` (`read_only` \| `workspace_write` \| `full_access`)  | `sandbox.filesystem.denyRead`, `denyWrite`                                                                              | `sandbox.network.policy.mode` (`deny` \| `allow_all`), `sandbox.network.deniedDomains`        | unsupported                             |

`unsupported` for the whole table: OpenCode, Amp, Goose, Crush, ZCode, Kimi
Code. Crush's dangerous-command list and Kimi's guard are not sandboxes
([Session-Settings.md § Tools and shell](Session-Settings.md#tools-and-shell)).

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
