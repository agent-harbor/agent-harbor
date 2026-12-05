# OpenAI Codex CLI — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

OpenAI Codex CLI is a Rust-based command-line interface for OpenAI's Codex models, providing an AI-powered coding assistant with advanced sandboxing and execution capabilities.

- **Website**: <https://openai.com/blog/openai-codex/>
- **Documentation**: <https://github.com/OpenAI/openai-codex-cli>
- **GitHub**: <https://github.com/OpenAI/openai-codex-cli>
- **Version**: 0.27.0 (as of this writing)

### Task start-up command

Codex CLI can be started with a specific task prompt in several ways:

1. **Interactive session with prompt**:

   ```bash
   codex "Implement a user authentication system"
   ```

2. **Non-interactive execution**:

   ```bash
   codex exec "Generate unit tests for this function"
   ```

3. **Read from stdin**:

   ```bash
   echo "Refactor this legacy code" | codex exec -
   ```

4. **With specific model**:

   ```bash
   codex --model o3 "Implement a REST API endpoint"
   ```

5. **With sandbox mode**:
   ```bash
   codex --sandbox workspace-write "Modify these files safely"
   ```

### How to skip the initial onboarding screens on first launch of the agent?

To bypass Codex CLI's initial setup and authentication prompts for automated testing and programmatic integration:

1. **Configuration lives in `$CODEX_HOME`** (default `~/.codex/`): `config.toml` and `auth.json`. There is no `~/.config/codex/`. Source: <https://learn.chatgpt.com/docs/config-file/config-reference>, checked 2026-12-04. Agent Harbor's onboarding recipe is in [Codex.md § How to skip the initial onboarding screens](Codex.md#how-to-skip-the-initial-onboarding-screens-on-first-launch-of-the-agent).

2. **Set environment variables** for API access:

   ```bash
   export OPENAI_API_KEY="your-api-key"
   export OPENAI_BASE_URL="https://api.openai.com/v1"  # or custom server
   ```

3. **For an isolated home** (useful for testing), point `CODEX_HOME` at a directory you own:

   ```bash
   export CODEX_HOME=/path/to/custom/home/.codex
   codex exec "Your prompt here"
   ```

4. **Use non-interactive mode** to avoid any prompts:
   ```bash
   codex exec "Your prompt here"
   ```

**Key commands for automation:**

- `codex exec`: Non-interactive execution mode
- `--skip-git-repo-check`: Skip git repository verification (required for temporary workspaces)
- `--yes` or `-y`: Auto-confirm prompts (if supported by the version)
- `--sandbox`: Control file operation permissions

**Note:** Codex CLI is generally designed for programmatic use and has minimal onboarding requirements compared to interactive agents. The `--skip-git-repo-check` flag is essential when working with temporary directories or non-git workspaces.

### Checkpointing (point-in-time restore of chat + filesystem)

There is no evidence of an official checkpointing feature in the Codex CLI that restores both chat and filesystem to a specific moment. Some materials reference applying diffs, but this is not equivalent to AH’s checkpointing requirement.

- Scope: No official checkpoints. Diff application is not a full checkpoint/restore.
- Restore: N/A. Applying a diff is not a full restore, and requires manual Git management.

### Session continuation (conversation resume)

Codex persists sessions and resumes them (`codex resume`, `codex exec resume`); see [Codex.md § Session continuation](Codex.md#session-continuation-conversation-resume).

### Where are chat sessions stored?

`$CODEX_HOME/sessions/` (rollout JSONL); see [Codex.md § Where are chat sessions stored?](Codex.md#where-are-chat-sessions-stored).

### How is the use of MCP servers configured?

Codex is an MCP client: `[mcp_servers.<id>]` tables in `$CODEX_HOME/config.toml`, managed with `codex mcp`. Source: <https://learn.chatgpt.com/docs/config-file/config-reference>, checked 2026-12-04. The format and Agent Harbor's mapping are in [Codex.md § How to run the agent with a set of MCP servers?](Codex.md#how-to-run-the-agent-with-a-set-of-mcp-servers).

### Support for custom hooks

Codex has lifecycle hooks in the Claude Code shape (`PreToolUse`, `PermissionRequest`, `PostToolUse`, `Pre/PostCompact`, `UserPromptSubmit`, `SubagentStart/Stop`, `Stop`, `Pre/PostModelRequest`, `Interrupt`, `SessionStart/End`), configured in `hooks.json` files or `[hooks]` in a config layer, each trusted by hash before it runs; the legacy per-turn `notify` command also remains. Source: <https://learn.chatgpt.com/docs/hooks>, checked 2026-12-04. Locations, trust and Agent Harbor's use are in [Codex.md § Support for custom hooks](Codex.md#support-for-custom-hooks).

Profiles are files: `-p, --profile <name>` layers `$CODEX_HOME/<name>.config.toml`; `[profiles.<name>]` tables are not read since Codex 0.134. Runtime overrides use `-c, --config key=value`.

### Credentials

Codex CLI uses OpenAI authentication with the following precise storage locations:

**Authentication methods:**

- **API Key authentication**: `codex login --api-key <API_KEY>`
- **Interactive login**: `codex login` (launches browser for OAuth)
- **Login status**: `codex login status` shows current authentication state
- **Logout**: `codex logout` removes stored credentials

**Configuration files:**

- **Main config file**: `$CODEX_HOME/config.toml` (default `~/.codex/config.toml`) - default model settings, sandbox and approval settings, MCP servers, hooks
- **Credentials**: `$CODEX_HOME/auth.json`
- **Profiles**: separate `$CODEX_HOME/<name>.config.toml` files selected with `--profile`

**Environment variables:**

- Standard OpenAI environment variables (OPENAI_API_KEY, etc.)
- Custom configuration overrides via environment variables

**Precise storage paths:**

- **Configuration directory**: `~/.codex/`
- **Config file**: `~/.codex/config.toml`
- **Authentication tokens**: Stored within the config file or OS keychain (depending on authentication method)

**Subscription-backed headless credential (AH).** Consumer plans (Free/Go/Plus/Pro) have **no
portable token** — Codex uses rotating OAuth with **refresh-token reuse-detection**
(`refresh_token_reused`/`_invalidated`, confirmed in source), so AH keeps consumer Codex as a
**per-executor lineage** recovered by re-login, never shared live. **Business/Enterprise** workspaces
can issue a `CODEX_ACCESS_TOKEN` (`codex login --with-access-token`, admin console) with a short,
workspace-controlled expiry (~7–90d) — a shareable long-lived credential on the short cycle. See the
[credential-kind taxonomy](../Credential-Automation-Discovery.md) and
[Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md).

How a running session's account can be switched, measured for every pinned version:
[Codex.md § Credential switching](Codex.md#credential-switching).

### Agent Harbor Output Options Mapping

Codex supports JSON output via the `--json` flag when using the `exec` subcommand.

| AH Option                     | Values      | Codex Option           | Notes                                       |
| ----------------------------- | ----------- | ---------------------- | ------------------------------------------- |
| `--output-format=text`        | text        | (default)              | Full TUI with live updates                  |
| `--output-format=basic-text`  | basic-text  | `exec` subcommand      | Line-by-line output without animations      |
| `--output-format=json`        | json        | `--json` (with `exec`) | JSON output at completion                   |
| `--output-format=stream-json` | stream-json | `--json` (with `exec`) | Newline-delimited JSON events               |
| `--non-interactive`           | -           | `exec` subcommand      | Non-interactive mode, exits after execution |

**Non-Interactive Mode:**

Codex CLI supports non-interactive execution via the `exec` subcommand:

```bash
codex exec "Generate unit tests for this function"
echo "Refactor this legacy code" | codex exec -
```

In this mode, Codex:

- Executes the prompt in headless mode without TUI
- Exits after completing the task (no follow-up prompts)
- Suitable for scripting, CI/CD pipelines, and automation
- Can be combined with `--json` for machine-readable output
- Supports `--full-auto` for fully autonomous execution

**Supported Combinations:**

| Agent TUI Style | Output Format | Output Flavor | Supported | Codex Args             | Fallback               |
| --------------- | ------------- | ------------- | --------- | ---------------------- | ---------------------- |
| animated        | text          | native        | ✓         | (default)              | -                      |
| basic           | text          | native        | ✓         | (default, interactive) | -                      |
| non-interactive | text          | native        | ✓         | `exec`                 | -                      |
| animated        | json          | native        | ✗         | -                      | non-interactive + json |
| basic           | json          | native        | ✗         | -                      | non-interactive + json |
| non-interactive | json          | native        | ✓         | `exec --json`          | -                      |
| animated        | stream-json   | native        | ✗         | -                      | non-interactive + json |
| basic           | stream-json   | native        | ✗         | -                      | non-interactive + json |
| non-interactive | stream-json   | native        | ✓         | `exec --json`          | -                      |
| \*              | \*            | ah            | ✓         | Normalized by AH       | -                      |

Notes:

- Codex supports JSON output via `--json` flag only with the `exec` subcommand
- Use `exec` subcommand for non-interactive mode (headless execution)
- JSON output requires non-interactive mode (falls back automatically)
- In `basic` mode, Agent Harbor stays running for follow-up prompts
- Output flavor `ah` requires Agent Harbor to normalize the JSON output
- Use `--strict-output-spec` to fail instead of falling back

### Model Selection

Codex CLI supports multiple OpenAI models:

**Default Model:**

- `o4-mini` (default on most platforms)
- `gpt-5-codex` (macOS/Linux)
- `gpt-5` (Windows)

**Available Models:**

- `gpt-5.1-codex-max`, `gpt-5.1-codex`, `gpt-5.1-codex-mini`
- `gpt-5-codex`, `gpt-5`, `gpt-5-mini`, `gpt-5-nano`
- `gpt-4.1`, `o4-mini`
- Third-party models via Ollama or custom providers

**Selection Methods:**

1. **Interactive `/model` command**: Type `/model` during a session to change models
2. **CLI `--model` flag**: Specify model at launch (e.g., `codex --model gpt-5`)
3. **Configuration file**: Set in `~/.codex/config.toml`

**Programmatic Model Discovery:**

Codex CLI doesn't expose a direct model listing command. Agent Harbor uses:

- Query OpenAI API: `GET https://api.openai.com/v1/models` (requires `OPENAI_API_KEY`)
- Parse known model list from documentation
- For third-party providers (Ollama), query their model endpoints

**Agent Harbor Integration:**

```bash
# List available models for Codex
ah agent models --agent codex

# Start with specific model
ah agent start --agent codex --model gpt-5
```

### Skill Files

Documented locations: repo `.agents/skills/` (cwd up to the project root), user `$HOME/.agents/skills/`, admin `/etc/codex/skills/`. Source: <https://learn.chatgpt.com/docs/build-skills>, checked 2026-12-04. Codex also still reads the deprecated `$CODEX_HOME/skills/`, which is where Agent Harbor's launcher writes skills (`supports_skills()` is `true`); the Extensions translator uses `.agents/skills/`. Details and the reason are in [Codex.md § Skill Files](Codex.md#skill-files).

### Known Issues

- **Git repository dependency**: By default requires execution within a Git repository
- **Sandbox limitations**: Sandbox modes may have performance or functionality limitations
- **Experimental MCP**: MCP server functionality is marked as experimental
- **OpenAI API dependency**: Requires active OpenAI API access and is subject to rate limits
- **Limited session management**: Less sophisticated session resumption compared to other agents
- **Configuration complexity**: Advanced configuration requires understanding of TOML structure

## Findings — Session File Experiments (2025-09-10)

- Tooling: `docs/research/Tools/SessionFileExperiments/codex.py` documents lack of persistent sessions and demonstrates diff-centric workflows.
- Recommendation: For Time Travel, rely on external session recording and filesystem snapshots; Codex execution remains stateless per invocation.
