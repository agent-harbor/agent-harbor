# VS Code Extensions — Integration Note

> **A survey, not a status page.** This note records a survey, written in October 2025, of the
> coding agents that ship mainly as VS Code extensions and of what Agent Harbor _could_ integrate.
> It is not the authority on what Agent Harbor supports. The supported set is the `AgentSoftware`
> variants whose `has_direct_launcher()` is true (`crates/ah-domain-types/src/agent.rs`), the rule
> the supported-set note of the [agent description template](3rd-Party-Agent-Description-Template.md)
> states; that note's own list of names is incomplete, and the code decides. The ✅ and ❌ marks on
> agents in § "Recommendation for Agent Harbor" and § "Summary" follow the code; where they
> disagree with it, the code wins. The Cline, Cursor and Copilot sections below say what Agent
> Harbor does with each product and link the specs that own it.

## Overview

Several popular AI coding agents are primarily available as VS Code extensions rather than standalone CLI tools. This document surveys how they could be integrated with Agent Harbor.

## VS Code Extensions in Agent List

The following tools from the template list are VS Code extensions:

1. **Cursor VS Code Extension** - Built into Cursor IDE (fork of VS Code)
2. **GitHub Copilot VS Code Extension** - Extension for VS Code/IDEs
3. **Cline** (formerly Claude Dev) - VS Code extension; also ships a CLI, `@cline/cli` (see [Cline](#cline))
4. **Kilo Code** - VS Code/JetBrains extension
5. **Roo Code** - VS Code extension (fork of Cline)

## Integration Possibilities ✅

**UPDATE**: VS Code extensions ARE suitable for CLI integration through automation!

VS Code provides multiple mechanisms for programmatic extension control:

### Automation Approaches

1. **Command-Line Interface**
   - `code --wait`: Block until window closes (CI/CD friendly)
   - `code --goto`: Open files at specific locations
   - `code --inspect-extensions=<port>`: Enable debugging protocol
   - `code --command`: Execute extension commands (if exposed)

2. **Chrome DevTools Protocol (CDP)**
   - VS Code extension host supports CDP
   - Can connect via Puppeteer/Playwright
   - Full programmatic control over extension state
   - Execute commands, monitor events, capture output

3. **Extension API Automation**
   - `vscode.commands.executeCommand()`: Programmatic command execution
   - Custom bridge extension: HTTP/WebSocket API for external control
   - File watchers: Filesystem-based command triggering

4. **Community Solutions**
   - Cline: Active development of remote control API (GitHub #2622)
   - Agent Maestro: Extension with partial automation support
   - WebSocket-based control: Working prototypes exist

### Recommended Integration Strategy

**For Agent Harbor:**

1. **Phase 1 (MVP)**: Command Palette automation via `code --command`
2. **Phase 2 (Robust)**: Custom "Agent Harbor VS Code Bridge" extension
   - Local HTTP/WebSocket server
   - Forward commands to Cline/Kilo/Roo Code
   - Return results to Agent Harbor
3. **Phase 3 (Long-term)**: Contribute upstream APIs to extension projects

See [VS-Code-Extension-Automation.md](VS-Code-Extension-Automation.md) for detailed implementation strategies.

## Specific Extension Notes

### Cline

- **Type**: VS Code extension, and a CLI
- **GitHub**: <https://github.com/cline/cline>
- **Description**: Autonomous coding agent for VS Code
- **CLI availability**: Yes, the Cline CLI (`@cline/cli`)
- **Installation**: VS Code Marketplace (the extension)
- **Modes**: Plan mode (read-only) and Act mode (read/write)
- **Open source**: Yes, highly popular (3.2M+ users)

**Agent Harbor integration**: the notification hook, and nothing more. Agent Harbor's
`ah agent notification-hook --format cline` is a Cline CLI `PostToolUse` hook: Cline runs it after
each tool call, and it hands the model the session's notifications not yet delivered, at most eight
a run (`MAX_EVENTS_PER_DELIVERY`). The hook contract
is verified against `@cline/cli` 3.0.71 (`notification_capability::VERIFIED_VERSIONS` in
`crates/ah-agents/src/notification_capability/capability.rs`), and `install_cline_hook()` writes
the hook script for a caller that manages a Cline install. There is no Cline launcher: Cline is
not in the supported set, so no `ah` launch path installs the hook. See
[Agent-Notification-Channel.md § Hook-mediated delivery](../Agent-Notification-Channel.md#hook-mediated-delivery-native-hook).
Agent Harbor does not drive the Cline extension; that would take the VS Code automation this note
surveys.

### Kilo Code

- **Type**: VS Code/JetBrains extension
- **GitHub**: <https://github.com/Kilo-Org/kilocode>
- **Description**: Open-source AI agent for VS Code (fork of Roo/Cline)
- **CLI availability**: No standalone CLI
- **Installation**: VS Code Marketplace, Open VSX
- **Features**: 400+ LLMs, MCP support
- **Open source**: Yes

**Agent Harbor integration**: Not feasible without CLI interface.

### Roo Code

- **Type**: VS Code extension
- **GitHub**: <https://github.com/RooCodeInc/Roo-Code>
- **Description**: VS Code extension, fork of Cline
- **CLI availability**: No standalone CLI
- **Installation**: VS Code Marketplace
- **Modes**: Code, Architect, Ask modes
- **Open source**: Yes

**Agent Harbor integration**: Not feasible without CLI interface.

### Cursor VS Code Extension

- **Note**: Cursor is a full IDE (VS Code fork), not just an extension
- **Cursor CLI**: Available separately as `cursor-cli` / `cursor-agent` (see [Cursor-CLI.md](Cursor-CLI.md))

**Agent Harbor integration**:

- **The Cursor IDE**: `ah cursor-gui` launches it (`AgentSoftware::Cursor`, in the supported set).
  It opens a new Cursor window on the task's branch workspace and submits the task prompt there.
  See [Cursor.md](Cursor.md).
- **The Cursor CLI**: `ah cursor` launches it (`AgentSoftware::CursorCli`), with no editor. Use it
  for headless runs; `--non-interactive` runs a single turn
  ([CLI/direct-launchers.md](../CLI/direct-launchers.md)). See [Cursor.md](Cursor.md) and
  [Cursor-CLI.md](Cursor-CLI.md).
- **Cursor's sessions**: `ah session-file` reads the IDE's and the CLI's conversation stores
  (read-only: a source of `convert`, never a target). See
  [CLI/session.md § `ah session-file`](../CLI/session.md#ah-session-file).

### GitHub Copilot VS Code Extension

- **Note**: GitHub Copilot has both extension and CLI versions
- **Copilot CLI**: Available separately (documented in [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md))

**Agent Harbor integration**:

- **Copilot Chat in VS Code**: not launched; its sessions are read. `ah session-file` reads a VS
  Code chat session (`chatSessions/<id>.json`, or its `.jsonl` log) as its read-only
  `copilot-chat` source, converted by `crates/ah-agents/src/session_watchers/copilot_chat.rs`, and
  `ah session import` converts one into an AHR recording. See
  [CLI/session.md § `ah session-file`](../CLI/session.md#ah-session-file) and
  [Native-Session-Migration.md](../Native-Session-Migration.md); the file format is in
  [VSCode-Copilot-Chat-Session-Format.md](../../docs/research/VSCode-Copilot-Chat-Session-Format.md).
- **The Copilot CLI**: `ah copilot` launches it (`AgentSoftware::Copilot`, in the supported set),
  with no editor. Use it for headless runs; without `--non-interactive` it opens Copilot's
  interactive terminal UI, with it Copilot runs a single turn
  ([CLI/direct-launchers.md](../CLI/direct-launchers.md)). See
  [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md).

## Recommendation for Agent Harbor

### High Priority (Standalone CLI)

The survey found standalone CLI tools for these and recommended integrating them first. ✅ marks
an agent in the supported set, with the `ah` command that launches it; ❌ marks one that is not.

- ✅ **Claude Code** — `ah claude`
- ✅ **Cursor CLI** — `ah cursor`
- ✅ **Codex CLI** — `ah codex`
- ✅ **Goose** — `ah goose`
- ✅ **Gemini CLI** — `ah gemini`
- ✅ **OpenCode** — `ah opencode`
- ✅ **Qwen Code** — `ah qwen`
- ❌ **Windsurf** (an IDE) — no launcher. Agent Harbor reads its Cascade conversations (`ah session-file`, `ah session import`; [CLI/session.md § `ah session-file`](../CLI/session.md#ah-session-file)), and the Open IDE action can open a task in it (`OpenIdePreference`)
- ✅ **GitHub Copilot CLI** — `ah copilot`
- ❌ **Crush** — no launcher
- ✅ **Amp** — `ah amp`
- ❌ **Groq Code CLI** — no launcher, and not in the dev shell
- ❌ **OpenHands** (uv/Python) — no launcher, and not in the dev shell

Windsurf, Crush and Groq Code CLI have no `AgentSoftware` variant: the template counts them among
the tools studied for reference, not the supported set. The supported set also holds agents this
survey did not cover, for example Grok Build (`ah grok`), Muse Code (`ah muse`), the Z.ai CLI
(`ah zcode`), MiniMax Code (`ah minimax-code`) and AntiGravity (`ah agy`).

Where the dev shell gets each agent it carries is `aiCodingAgents` in `nix/package-sets/tools.nix`,
not this note. Its Codex, for example, is upstream OpenAI Codex at the version
`nix/agent-versions.nix` pins (`codex-default-package`).

### Medium Priority (VS Code Extensions via Automation)

These can be integrated through VS Code automation:

- 🔄 **Cline** - VS Code extension, automation via CDP/bridge extension
- 🔄 **Kilo Code** - VS Code extension, automation via CDP/bridge extension
- 🔄 **Roo Code** - VS Code extension, automation via CDP/bridge extension

**Integration approach**: Develop "Agent Harbor VS Code Bridge" extension that exposes HTTP/WebSocket API for controlling these extensions programmatically.

### Low Priority (Deprecated)

- ⚠️ **Sourcegraph Cody CLI** - Deprecated July 2025, replaced by Amp

## Summary

**Of the original agent types listed:**

- **12** were listed with standalone CLI interfaces (Windsurf, an IDE, among them), plus OpenHands
  (uv/Python). **9** of the 12 are in Agent Harbor's supported set; Windsurf, Crush and Groq Code
  CLI are not. Cline also ships a CLI (see [Cline](#cline)).
- **3** are VS Code extensions that CAN be automated via VS Code's programmatic APIs
- **1** is deprecated (Cody CLI → replaced by Amp)

**Integration Status** (the supported set decides; see the top of this note):

- ✅ **Launched by Agent Harbor**: those 9 CLI agents, and the Cursor IDE (`ah cursor-gui`)
- 📖 **Sessions read, not launched**: VS Code Copilot Chat and Windsurf (`ah session-file`,
  `ah session import`)
- 🔔 **Notification hook contract only** (no `ah` command installs it): the Cline CLI, verified
  against `@cline/cli` 3.0.71
- 🔄 **Automation possible**: 3 VS Code extensions (Cline, Kilo, Roo)
- 📋 **Future work**: Develop VS Code Bridge extension for robust automation

**Key Finding**: VS Code extensions are NOT blocked from integration - they require a different approach using VS Code's automation capabilities (CDP, command API, custom bridge extension).

For Agent Harbor:

1. **Short term**: Use the agents in the supported set, each through its `ah` launcher
2. **Medium term**: Prototype VS Code automation with existing tools
3. **Long term**: Develop Agent Harbor VS Code Bridge for robust extension control
