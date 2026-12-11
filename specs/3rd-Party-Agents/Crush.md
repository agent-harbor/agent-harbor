<!-- cspell:words crushrc crushignore -->

# Crush — Integration Notes

## Overview

Crush is Charmbracelet's "glamorous AI coding agent" for the terminal, featuring a beautiful TUI interface and extensive AI provider support.

- **Website**: <https://charm.land/blog/crush-comes-home/>
- **Documentation**: <https://github.com/charmbracelet/crush>
- **GitHub**: <https://github.com/charmbracelet/crush>
- **nix-ai-tools**: Available as `crush` package (version 0.11.1 in nix-ai-tools)
- **Version tested**: 0.11.1 (from nix-ai-tools)
- **Short description**: Open-source terminal AI coding agent with LSP integration, MCP support, and beautiful Bubble Tea TUI

### Task start-up commands

Crush can be started with various invocations:

1. **Direct interactive mode**:

   ```bash
   crush
   ```

2. **Interactive vs non-interactive**: Crush is primarily an interactive TUI application; non-interactive modes to be determined through `--help` documentation.

3. **Machine-readable output**: JSON output capabilities unknown; requires investigation.

4. **Session resumption**: Session management capabilities to be determined.

5. **Model specification**: Supports switching between AI models mid-session; configuration via JSON config files.

**Note**: Detailed command-line options require running `crush --help` to document fully.

### Configuration: `crushrc`

Crush's configuration is a **Bash script named `crushrc`**; the JSON files
(`crush.json`, `.crush.json`) are deprecated but still read. Source: <https://github.com/charmbracelet/crush/tree/main/docs> (Crush v0.105.0, the latest release),
checked 2026-12-04.

- **Precedence (first wins):** `./.crushrc` > `./crushrc` >
  `$XDG_CONFIG_HOME/crush/crushrc` > legacy `.crush.json` / `crush.json` >
  `/etc/crush/crush.json`.
- `crushrc` is executed as a trusted Bash script with `$CRUSH_VERSION` set.
  It calls Crush's configuration verbs: `option …`, `model …`, `provider add
…`, `mcp add …`, `hook add …`, `permissions …`, `lsp add …`.
- `CRUSH_GLOBAL_CONFIG`, `CRUSH_GLOBAL_DATA` and `CRUSH_DATA_DIR` relocate the
  global configuration and data; `crush --clean` resets them.

### Support for custom hooks

**Status: 13 lifecycle hook events, Claude Code-compatible.** Source: <https://github.com/charmbracelet/crush/tree/main/docs> (Crush v0.105.0, the latest release),
checked 2026-12-04.

- **Registration:** `hook add <Event> --matcher '<regex>' --command … --name
… --timeout …` in `crushrc`, or `hooks.<Event>[]` in the legacy JSON.
- **Events:** `PreToolUse`, `PostToolUse`, `PostToolUseFailure`,
  `PermissionRequest`, `PermissionResult`, `SessionStart`, `SessionEnd`,
  `TurnStart`, `TurnEnd`, `StopFailure`, `Interrupt`, `PreCompact`,
  `PostCompact`. Event names are case- and snake-insensitive.
- **Blocking and payload:** Claude Code's exit codes and JSON envelope.
  Environment: `CRUSH_EVENT`, `CRUSH_TOOL_NAME`, `CRUSH_TOOL_INPUT_COMMAND`,
  `CLAUDE_PROJECT_DIR`, among others.

Agent Harbor has no Crush launcher, so it installs no Crush hooks.

### Commands, instructions, skills, ignore files and modes

Source: <https://github.com/charmbracelet/crush/tree/main/docs> (Crush v0.105.0, the latest release) and `internal/commands/commands.go` at
<https://github.com/charmbracelet/crush/blob/main/internal/commands/commands.go>,
checked 2026-12-04.

- **Commands:** Markdown files in `~/.config/crush/commands/` and
  `~/.crush/commands/` (shown with the prefix `user:`) and
  `<data_dir>/commands/` (default `.crush/commands/`, prefix `project:`).
  Subdirectories join with `:` (`user:git:review`). Named `$UPPER_SNAKE`
  placeholders (regex `\$([A-Z][A-Z0-9_]*)`) are prompted for, and all are
  required. MCP prompts also appear as commands.
- **Instructions:** global `~/.config/crush/CRUSH.md` and
  `~/.config/AGENTS.md` (`option global-context-path` replaces both); project
  `AGENTS.md`, `CRUSH.md`, `CLAUDE.md`, `GEMINI.md`, `.cursorrules`,
  `.github/copilot-instructions.md`, `CLAUDE.local.md`, `CRUSH.local.md`;
  `option context-path` adds more.
- **Skills:** `~/.config/agents/skills`, `~/.config/crush/skills`,
  `~/.agents/skills`, `~/.claude/skills`, `.agents/skills`, `.crush/skills`,
  `.claude/skills`; `option skill-path`, `global-skill-path`,
  `disable-skill`. `user-invocable: true` puts a skill in the command
  palette.
- **Ignore file:** `.crushignore` (gitignore syntax) in the project root or a
  subdirectory, applied on top of `.gitignore`.
- **Modes and permissions:** `option default-mode normal|yolo|sysadmin|plan`;
  `-y` (yolo), `-yy` (sysadmin), `--normal`; `permissions allow|deny
<tools>`; `permissions safe|block|unblock <cmd>` against a built-in list of
  dangerous commands.

### How to skip the initial onboarding screens on first launch of the agent?

**Status: TO BE DETERMINED**

As Crush uses configuration files, likely approaches:

- Pre-create configuration JSON in expected locations
- Set environment variables for API keys
- Use command-line flags (to be documented from `--help`)

Further testing needed.

### Checkpointing (point-in-time restore of chat + filesystem)

**Status: NO built-in checkpointing found**

- **Official checkpointing**: Not documented in available materials
- **Scope**: N/A
- **Restore semantics**: N/A
- **Operational notes**: Use external tooling for filesystem snapshots

### Session continuation (conversation resume)

**Status: TO BE DETERMINED**

Session management capabilities need to be investigated by:

- Examining configuration directory structure
- Testing session persistence across restarts
- Reviewing source code if needed

### Where are chat sessions stored?

Based on typical Charmbracelet application patterns:

**Likely locations:**

- **Linux/macOS**: `~/.config/crush/` or `~/.local/share/crush/`
- **Windows**: `%APPDATA%\crush\` or `%LOCALAPPDATA%\crush\`

Crush stores logs locally in project directories:

- `./.crush/logs/crush.log` (per-project logs)

Investigation required to confirm session storage paths.

### What is the format of the persistent chat sessions?

**Status: UNKNOWN**

Session format needs investigation. As Crush is open-source, reviewing the codebase at <https://github.com/charmbracelet/crush> may reveal session serialization details.

### Reverse‑engineering policy for session formats

**Recommended procedure:**

1. Install Crush and run minimal session
2. Inspect `~/.config/crush/` and `./.crush/` directories
3. Examine created files for serialization format
4. Review source code for session management logic
5. Test session resumption if supported
6. Document findings

### How to run the agent with a set of MCP servers?

Crush supports Model Context Protocol (MCP) through three transport types:

- **stdio**: Standard input/output based servers
- **http**: HTTP-based servers
- **sse**: Server-Sent Events based servers

**Configuration method:** `mcp add <name> --type stdio|http|sse …` in
`crushrc` (see [Configuration: `crushrc`](#configuration-crushrc)), or the
`mcp` object of the legacy JSON configuration. Source: <https://github.com/charmbracelet/crush/tree/main/docs> (Crush v0.105.0, the latest release), checked
2026-12-04.

### Credentials

Crush supports multiple AI provider authentication:

**Supported providers:**

- Anthropic
- OpenAI
- Gemini (Google)
- Groq
- AWS Bedrock (Claude)
- Azure OpenAI
- OpenAI-compatible APIs (Ollama, etc.)

**Configuration storage:**

Providers and models are configured in `crushrc` (`provider add …`,
`model large|small <provider>/<id>`), or in the legacy JSON's `providers` and
`models` objects; see [Configuration: `crushrc`](#configuration-crushrc).

**Privacy**: Crush emphasizes local storage; no data sent to Charm's servers beyond basic functionality.

### Known issues and quirks

- **Open-source**: Actively developed on GitHub, community-driven
- **Platform support**: macOS, Linux, Windows (PowerShell and WSL), FreeBSD, OpenBSD, NetBSD
- **Built with Go**: Fast performance and cross-platform compatibility
- **TUI-based**: Beautiful terminal interface using Bubble Tea framework
- **LSP integration**: Language Server Protocol support for real-time code intelligence
- **MCP support**: Extensive Model Context Protocol integration
- **Local LLM support**: Works with Ollama and other local models
- **Community**: Large community (150,000+ GitHub stars for Charmbracelet projects)
- **Installation**: Available via Homebrew, npm, Go, Scoop, Nix
- **Not in nixpkgs**: Currently requires manual installation or nix run from external flake

## Installation Methods

**Package managers:**

```bash
# Homebrew
brew install charmbracelet/tap/crush

# NPM
npm install -g @charmland/crush

# Nix (from external flake)
nix run github:numtide/nix-ai-tools#crush

# Arch Linux
yay -S crush-bin

# Windows
winget install crush
scoop install crush
```

## Research Status

This document requires hands-on testing to complete. Key next steps:

1. Install Crush and capture `crush --help` output
2. Test MCP server configuration
3. Examine session management capabilities
4. Document API key configuration for various providers
5. Test with mock LLM API server
6. Investigate possibility of adding to nixpkgs or creating custom derivation

**Note**: Crush is available in the nix-ai-tools flake and has been added to Agent Harbor's flake.nix.

## Integration with Agent Harbor

**Available in flake.nix**: Yes, via `nix-ai-tools.packages.${system}.crush`

**Binary name**: `crush`
