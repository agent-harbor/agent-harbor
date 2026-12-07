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

A snapshot of the [configuration facet](README.md#capability-facets-and-the-launch-report)
taken from the survey's documentation and source on 2026-12-04; unmeasured, so
every row is `unverified` until the implementing milestone measures it.

| Agent       | Servers                                                                                                                 | `enabled`              |
| ----------- | ----------------------------------------------------------------------------------------------------------------------- | ---------------------- |
| OpenCode    | `lsp.<name>` (`command`, `extensions`, `env`) in 1.19 (V1); V2 accepts the key and runs nothing, so `unsupported` on V2 | `lsp: false`           |
| Crush       | `lsp add <name> --command … --args … --env …` in the session `crushrc`                                                  | `option auto-lsp`      |
| Grok Build  | `$GROK_HOME/lsp.json` (the `.lsp.json` shape: `command`, `args`, `extensionToLanguage`)                                 | `[features] lsp_tools` |
| Qwen Code   | `.lsp.json` in the session home                                                                                         | `tools.lspEnabled`     |
| Copilot CLI | `$COPILOT_HOME/lsp-config.json` (shape not yet read)                                                                    | unverified             |
| Claude Code | a session plugin's `.lsp.json` (`--plugin-dir`)                                                                         | unverified             |

`unsupported`: Codex, Gemini CLI, Cursor CLI, Amp, Goose, Antigravity, Muse,
ZCode, MiniMax Code, Kimi Code.

## Example

```toml
[agent-config.lsp.servers.rust-analyzer]
command = ["rust-analyzer"]
languages = { ".rs" = "rust" }

[agent-config.agents.opencode.lsp]
enabled = false            # this agent only (README § Per-agent forms)
```
