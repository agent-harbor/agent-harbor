---
title: Shared Agent Configuration — Language Servers
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode gopls -->

# Language servers

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2, SAC-AREQ3 and SAC-AREQ4. Security-critical (a server is a
> command the agent runs; [README § Security](README.md#security)).

Five surveyed agents start language servers to give the model diagnostics, or
an `lsp` tool, after it edits a file. Each names the server's command and the
file types it serves. `agent-config.lsp` declares them once.

## Keys

| Key                                   | Type                                | Meaning                                                                                    |
| ------------------------------------- | ----------------------------------- | ------------------------------------------------------------------------------------------ |
| `agent-config.lsp.enabled`            | bool                                | Language-server support on or off. `false` turns off the agent's own built-in servers too. |
| `agent-config.lsp.servers.<name>`     | table                               | A server. Named-item rules of [README § The model](README.md#the-model).                   |
| `….command`                           | argv array                          | The command. Required.                                                                     |
| `….env`                               | table of strings                    | Its environment. Each variable is consented as an `agent-config.env` variable is.          |
| `….languages`                         | table: file extension → language id | The files it serves (`".rs" = "rust"`). Required.                                          |
| `….agents`, `….enabled`, `….required` | as for commands                     |                                                                                            |

A server definition from a repository or workspace layer needs consent, keyed
`agent-config.lsp.servers.<name>` with the definition's canonical JSON as the
text.

## Native forms

A snapshot of the [configuration facet](README.md#capability-facets-and-the-launch-report),
measured on 2026-12-07 against the installed agents ([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md#language-servers); SAC-M11, approval:
pending); Qwen Code (not installed) keeps its documentation facts.

| Agent       | Servers                                                                                                                                                                                                    | `enabled`                                                                                                    |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| OpenCode    | `lsp.<name>` (`command`, `extensions`, `env`) in 1.19 (V1), in the session's configuration; V2 (2.x) accepts the key and runs nothing, so `unsupported`                                                    | `lsp: false`                                                                                                 |
| Grok Build  | `$GROK_HOME/lsp.json` (the `.lsp.json` shape: `command`, `args`, `extensionToLanguage`, `env`), in the managed home                                                                                        | `partial`: `[features] lsp_tools = false` hides the `lsp` tool only; diagnostics run while `lsp.json` exists |
| Qwen Code   | `.lsp.json` in the session home (documentation)                                                                                                                                                            | `tools.lspEnabled` (documentation)                                                                           |
| Copilot CLI | `$COPILOT_HOME/lsp-config.json`: `{"lspServers": {"<name>": {"command", "args", "fileExtensions": {".rs": "rust"}}}}` (`fileExtensions` required; `env` has no form, `partial` for a server that sets one) | unsupported (`lsp.enabled` is an unknown key)                                                                |
| Claude Code | a session plugin's `.lsp.json` (`--plugin-dir`; `command`, `args`, `extensionToLanguage`, `env`)                                                                                                           | unsupported (`ENABLE_LSP_TOOL` is listed, but how it is read was not found)                                  |

`unsupported`: Codex, Gemini CLI, Cursor CLI, Amp, Goose, Antigravity, Muse,
MiniMax Code; ZCode is `unverified`. Crush's `lsp add` (measured) has no
Agent Harbor launcher. The agents that read every server from one file get
that file once, holding every server of the launch; it is created by the
delivery rules and never replaces an existing file (`location-occupied`).

## Example

```toml
[agent-config.lsp.servers.rust-analyzer]
command = ["rust-analyzer"]
languages = { ".rs" = "rust" }

[agent-config.agents.opencode.lsp]
enabled = false            # this agent only (README § Per-agent forms)
```
