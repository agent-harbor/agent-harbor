<!-- cspell:words timeoutSec userPromptTransformed agentStop errorOccurred applyTo modelPolicy bashEnv disabledSkills skillDirectories ignoredSkillsLocations -->

# GitHub Copilot CLI — Integration Notes

## Overview

GitHub Copilot CLI is GitHub's command-line interface that brings AI-powered coding assistance directly to the terminal, featuring autonomous agentic capabilities.

- **Website**: <https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli>
- **Documentation**: <https://docs.github.com/en/copilot/concepts/agents/about-copilot-cli>
- **GitHub**: <https://github.com/github/copilot-cli>
- **Version tested**: Latest stable (as of this writing)
- **Short description**: Standalone CLI tool for AI-powered coding with autonomous agent capabilities, replacing the older gh extension

### Task start-up commands

GitHub Copilot CLI can be started in several ways:

1. **Launch interactive session**:

   ```bash
   copilot
   ```

2. **Start with specific model**:

   ```bash
   copilot --model gpt-5
   copilot --model claude-sonnet-4
   copilot --model claude-sonnet-4.5  # default
   ```

3. **Execute prompt directly** (non-interactive):

   ```bash
   copilot -p "Fix the bug in main.js" --allow-all-tools
   ```

4. **Resume sessions**:

   ```bash
   copilot --resume              # Resume latest session
   copilot --resume session-id   # Resume specific session
   copilot --continue            # Resume most recent session
   ```

5. **Authentication**:

   ```bash
   export GH_TOKEN=ghp_...  # or GITHUB_TOKEN
   export GITHUB_TOKEN=ghp_...
   copilot
   ```

6. **Path permissions**:
   copilot --add-dir ~/workspace --add-dir /tmp
   copilot --allow-all-paths # Disable path verification

   ```
   copilot --allow-all-tools  # Auto-approve all tools (required for non-interactive)
   ```

   _Note: **Use with caution:** `--allow-all-tools` gives Copilot CLI unrestricted permission to run any command it deems necessary, without asking for approval_

   ```
   copilot --allow-tool 'shell(git:*)' --deny-tool 'shell(git push)'
   ```

7. **Logging**:
   ```bash
   copilot --log-dir ./logs
   ```

**Interactive vs non-interactive**:

- Default: Interactive TUI mode
- `-p` flag: Direct prompt execution (non-interactive)

**Session resumption**: Full session management with `--resume` and `--continue` options.

**Model specification**:

- Default: `claude-sonnet-4.5`
- Options: `gpt-5`, `claude-sonnet-4`, `claude-sonnet-4.5`
- Set via `--model` flag or `COPILOT_MODEL` env var

**Note**: This is the NEW standalone Copilot CLI (not the older `gh copilot` extension which is being deprecated).

### Support for custom hooks

Copilot CLI has a hooks system (<https://docs.github.com/en/copilot/reference/hooks-reference>, checked 2026-12-04):

- **Locations:** the policy directory; `.github/hooks/*.json`; `~/.copilot/hooks/*.json`; `hooks` in `.github/copilot/settings.json`, `.github/copilot/settings.local.json` and `~/.copilot/settings.json`; plugin `hooks.json`; agent-scoped hooks.
- **Events (camelCase):** `sessionStart`, `sessionEnd`, `userPromptSubmitted`, `userPromptTransformed`, `preToolUse`, `postToolUse`, `postToolUseFailure`, `permissionRequest`, `preCompact`, `subagentStart`, `subagentStop`, `agentStop`, `errorOccurred`, `notification`. The PascalCase Claude Code names are accepted too, with tool names mapped.
- **Shape:** `{"version": 1, "hooks": {"<event>": [ … ]}}`; each entry has `bash`, `powershell` or `command` (or `exec` + `args`), `cwd`, `env`, `timeoutSec` (default 30); types `command`, `http`, `prompt`. A `preToolUse` command hook **fails closed**: any non-zero exit denies the tool call. `disableAllHooks` turns them off.

Agent Harbor's turn-boundary hooks for TUI injection use this system (`TurnHookFormat::Copilot`).

**Authentication via Environment Variables** (verified):

````bash
# Set GitHub token
export GH_TOKEN=ghp_...
export GITHUB_TOKEN=ghp_...

# Run copilot - will use token automatically

**Non-interactive execution** (verified):
```bash
# Direct prompt execution with auto-approvals
copilot -p "task description" --allow-all-tools
````

- `GH_TOKEN` or `GITHUB_TOKEN`: Authentication token
- `COPILOT_ALLOW_ALL`: Set to "true" to auto-approve tools
- `COPILOT_MODEL`: Set default model (gpt-5, claude-sonnet-4, claude-sonnet-4.5)
- `COPILOT_HOME`: Relocates the whole configuration and state directory (default `$HOME/.copilot`); the `--config-dir` option is deprecated in its favour. `XDG_CONFIG_HOME` and `XDG_STATE_HOME` are read only by Copilot's migration code. Source: <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>, checked 2026-12-04

### Checkpointing (point-in-time restore of chat + filesystem)

**Status: NO OFFICIAL CHECKPOINTING SUPPORT**

GitHub Copilot CLI does not provide documented checkpointing functionality that restores both chat and filesystem state to a specific moment in time.

### Session Management

The GitHub Copilot CLI provides options to manage and resume conversational sessions, allowing you to maintain context between interactions.

`--continue`:
Reopens the most recent Copilot CLI session, restoring its context so you can pick up right where you left off. This is useful when continuing work or revisiting an earlier conversation.

`--session`:
Allows you to start or resume a specific named session. This helps organize different tasks or projects under separate session names, preserving context across multiple workflows.

**Resume by id (measured, 1.0.40, 2026-11-15).** `copilot --help` lists
`--resume[=value]` ("Resume from a previous session (optionally specify
session ID, task ID, or name …)"). A one-turn `copilot -p <prompt>` run
creates the directory `$COPILOT_HOME/session-state/<session-id>/`
(`COPILOT_HOME` defaults to `$HOME/.copilot`), holding `events.jsonl`,
`session.db` and `workspace.yaml`. `copilot --resume <session-id> -p
<prompt>`, with the id as a separate word, resumes that session: against an
OpenAI-compatible BYOK endpoint (`COPILOT_PROVIDER_BASE_URL`,
`COPILOT_PROVIDER_TYPE=openai`), the first request of the resumed turn
carries the session's earlier user and assistant messages. Source: the
native-id cell of `test_session_supervision_native_resume_history_matrix`
(`tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs`).

### Where are chat sessions stored?

Sessions live in `$COPILOT_HOME/session-state/<session-id>/` (`COPILOT_HOME` defaults to `$HOME/.copilot` on Linux and macOS and `%USERPROFILE%\.copilot\` on Windows). Source: <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>, checked 2026-12-04. Agent Harbor sets `HOME`, `USERPROFILE` and `COPILOT_HOME=<home>/.copilot` on every launch.

### How to run the agent with a set of MCP servers?

User MCP servers are stored in `$COPILOT_HOME/mcp-config.json` (default `~/.copilot/mcp-config.json`); custom agents carry their own `mcp-servers`, `copilot mcp` manages them, and `enabledMcpServers`/`disabledMcpServers` select them (<https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>, checked 2026-12-04). For information about the JSON structure of a MCP server definition, see [Extending GitHub Copilot coding agent with the Model Context Protocol (MCP)](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/extend-coding-agent-with-mcp#writing-a-json-configuration-for-mcp-servers).

**Agent Harbor Implementation:**

Agent Harbor configures MCP servers programmatically through the `AgentLaunchConfig.mcp_servers` field. The implementation in `crates/ah-agents/src/copilot.rs` follows this approach:

1. **MCP Server Configuration Structure**: Each MCP server is defined with:
   - `name`: Server identifier
   - `transport_type`: One of `stdio`, `http`, or `sse`
   - `command`: Executable command (for stdio transport)
   - `args`: Command arguments (for stdio transport)
   - `url`: Server URL (for http/sse transports)
   - `env`: Environment variables for the server process
   - `headers`: HTTP headers (for http/sse transports)
   - `timeout`: Request timeout in milliseconds
   - `tools`: List of tool names (defaults to `["*"]` if not specified - Copilot-specific)

2. **Configuration File Generation**: When MCP servers are configured:
   - A JSON configuration file is written to `<home_dir>/mcp-config.json`
   - The file contains all server definitions in GitHub Copilot's expected format
   - Transport-specific fields are included based on the `transport_type`
   - **Copilot-specific**: If `tools` field is not set, it automatically defaults to `["*"]` (all tools)

3. **Command-Line Integration**: The configuration is passed to GitHub Copilot via:

   ```bash
   copilot --additional-mcp-config @/path/to/mcp-config.json [other args...]
   ```

   **Note**: GitHub Copilot requires the `@` prefix for file paths, distinguishing it from other MCP-enabled agents.

4. **Supported Transport Types**:
   - **stdio**: Local process communication via stdin/stdout
     - Requires: `command`, `args` (optional), `env` (optional)
     - Example: Node.js MCP servers, Docker-based servers

   - **http**: HTTP-based communication
     - Requires: `url`, `headers` (optional), `timeout` (optional)
     - Example: Remote REST API servers

   - **sse**: Server-Sent Events streaming
     - Requires: `url`, `headers` (optional), `timeout` (optional)
     - Example: Real-time event streaming servers

5. **Tools Field Management**: GitHub Copilot-specific behavior:
   - If `tools` is `None` or not specified, it defaults to `["*"]` (all tools)
   - If `tools` is explicitly set, the custom list is preserved
   - This ensures servers work out-of-the-box without explicit tool configuration

6. **Multiple Server Support**: The configuration supports multiple MCP servers simultaneously, each with different transport types and settings.

This generates an `mcp-config.json` file and launches GitHub Copilot CLI with `--additional-mcp-config @/path/to/mcp-config.json`. The flag was not found in the current command reference (<https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference>, checked 2026-12-04) and Copilot is not installed on the survey hosts, so the Extensions translator keeps Copilot's MCP facet **unverified** until a launch against a current Copilot confirms it.

### Credentials

The credentials are stored in the `$HOME/.config/gh` directory. Within this directory the `hosts.yml` file can be found. That file maps GitHub hostnames (for example, github.com) to their corresponding oauth_token and other related authentication details. This structure mirrors how the GitHub CLI manages and stores authentication tokens.

**Authentication methods:**

1. **GitHub CLI (gh) authentication** (recommended):

   ```bash
   gh auth login
   # GitHub Copilot CLI inherits authentication from gh
   ```

2. **Personal Access Token (PAT)**:

   ```bash
   export GH_TOKEN="github_pat_..."  # a fine-grained token; 1.0.40 refuses classic ghp_ tokens
   export GITHUB_TOKEN="github_pat_..."  # Alternative
   ```

3. **OAuth token** (via interactive login):
   ```bash
   copilot
   /login  # Follow OAuth flow
   ```

**Prerequisites:**

- GitHub Copilot CLI installed and authenticated

**Subscription-backed headless credential (AH).** A **user-owned fine-grained PAT** with the
**`Copilot Requests`** permission (`COPILOT_GITHUB_TOKEN`) authenticates the CLI against the user's
**Copilot plan** and can be issued for **up to a year or non-expiring** — a shareable long-lived
credential. Inside GitHub Actions the built-in `GITHUB_TOKEN` works directly (since 2026-07). See the
cross-agent comparison in [Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md).

**Copilot CLI 1.0.40** reads `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN` (in that order),
then its stored login (the OS keychain, service `copilot-cli`, or the plaintext
`$COPILOT_HOME/config.json`: `copilotTokens` keyed `<host>:<login>`), then `gh auth token`. It
refuses classic `ghp_` tokens. It sends the token itself as `Authorization: Bearer` to the
Copilot model API (no Copilot-token exchange). A token starting with `openshell:resolve:env:`
is accepted without the check at `api.github.com` and sent to `api.githubcopilot.com`.

**Remote LLM proxy.** A Copilot account is a `gho_` or `github_pat_` token
(`ah credentials add copilot` / `import copilot`); the device's Copilot runs with the
`openshell:resolve:env:` placeholder and `--disable-builtin-mcps`, and the proxy replaces the
placeholder on `api.githubcopilot.com` only
([Remote-LLM-Proxy-Goose-Qwen-Copilot.md](../Remote-LLM-Proxy-Goose-Qwen-Copilot.md), decision
Q55).

### Credential switching

Not measured by the credential-switch probe
([Credential-Switching-Measurement.md](Credential-Switching-Measurement.md)). Copilot CLI keeps its
login in the OS keychain (service `copilot-cli`) unless the user agrees to the plaintext
`config.json`, whose token map's field name differs between releases (`copilot_tokens` in 1.0.21,
`copilotTokens` reported for 1.0.40) and has not been verified on a pinned release. Its credential is
a GitHub token sent as `Authorization: Bearer` with no client identity beside it, so the proxy's
substitution (decision Q55) rewrites nothing of the agent's own and ACS-AREQ1 is not at stake. Adding
a probe profile needs the verified plaintext format first.

### Agent Harbor Output Options Mapping

GitHub Copilot CLI has limited output format support.

| AH Option                     | Values      | Copilot CLI Option | Notes                                      |
| ----------------------------- | ----------- | ------------------ | ------------------------------------------ |
| `--output-format=text`        | text        | (default)          | Full TUI with live updates                 |
| `--output-format=basic-text`  | basic-text  | `-p` / `--prompt`  | Line-by-line output without animations     |
| `--output-format=json`        | json        | Not supported      | Fallback to text                           |
| `--output-format=stream-json` | stream-json | Not supported      | Fallback to text                           |
| `--non-interactive`           | -           | `-p` / `--prompt`  | Non-interactive mode, exits after response |

**Non-Interactive Mode:**

GitHub Copilot CLI supports non-interactive execution via the `-p` / `--prompt` flag:

```bash
copilot -p "Fix the bug in main.js" --allow-all-tools
copilot --prompt "Generate unit tests" --allow-all-tools
```

In this mode, Copilot CLI:

- Executes the prompt and prints the response to stdout
- Exits after completing the response (no follow-up prompts)
- Suitable for scripting, CI/CD pipelines, and automation
- Requires `--allow-all-tools` for programmatic use (auto-approves tool execution)
- Exits with nonzero codes on permission or communication errors

**Supported Combinations:**

| Agent TUI Style | Output Format | Output Flavor | Supported | Copilot CLI Args       | Fallback     |
| --------------- | ------------- | ------------- | --------- | ---------------------- | ------------ |
| animated        | text          | native        | ✓         | (default)              | -            |
| basic           | text          | native        | ✓         | (default, interactive) | -            |
| non-interactive | text          | native        | ✓         | `-p --allow-all-tools` | -            |
| animated        | json          | native        | ✗         | -                      | text         |
| basic           | json          | native        | ✗         | -                      | text         |
| non-interactive | json          | native        | ✗         | -                      | text         |
| animated        | stream-json   | native        | ✗         | -                      | text         |
| basic           | stream-json   | native        | ✗         | -                      | text         |
| non-interactive | stream-json   | native        | ✗         | -                      | text         |
| \*              | \*            | ah            | ~         | Normalized by AH       | text parsing |

Notes:

- Copilot CLI does not have native JSON output support (feature requested in GitHub issues)
- `-p` / `--prompt` enables non-interactive mode (exits after response)
- In `basic` mode, Agent Harbor stays running for follow-up prompts
- `/share` command exports sessions as Markdown (not JSON)
- Output flavor `ah` requires Agent Harbor to parse text output
- Use `--strict-output-spec` to fail instead of falling back to text

### Model Selection

GitHub Copilot CLI supports multiple AI models:

**Default Model:**

- Claude Sonnet 4.5 (default)

**Available Models:**

- Claude Sonnet 4
- GPT-5
- Additional models as part of GitHub Copilot subscription

**Selection Methods:**

1. **Interactive `/model` command**: Type `/model` to see a dropdown/picker of available models
2. **Persistent selection**: Selected model is saved and used for future sessions

**Programmatic Model Discovery:**

Copilot CLI queries its backend for available models when `/model` is invoked. There's no direct API for listing models programmatically.

**Known Issues:**

- Some CLI versions have bugs where the model list doesn't load correctly on startup
- If you see "no available models" error, try:
  - Update `gh` CLI: `gh extension upgrade copilot`
  - Reauthenticate: `gh auth refresh -h github.com -s copilot`

**Agent Harbor Integration:**

```bash
# List available models for Copilot
ah agent models --agent copilot

# Start with specific model
ah agent start --agent copilot --model claude-sonnet-4
```

### Skill Files

Copilot CLI reads Agent Skills (`<name>/SKILL.md`). Locations (<https://docs.github.com/en/enterprise-cloud@latest/copilot/reference/customization-cheat-sheet> and <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>, checked 2026-12-04):

| Scope    | Location                                                                                             |
| -------- | ---------------------------------------------------------------------------------------------------- |
| Project  | `.github/skills/`, `.agents/skills/`, `.claude/skills/`, and `.github/skills/` in parent directories |
| Personal | `$COPILOT_HOME/skills/` (default `~/.copilot/skills/`), `~/.agents/skills/`                          |
| Other    | plugins, `COPILOT_SKILLS_DIRS`, `--add-dir`, bundled, remote organisation skills                     |

The first skill found with a name wins. Frontmatter: `name` and `description` (required, at most 1024 characters), `argument-hint`, `allowed-tools`, `user-invocable`, `disable-model-invocation`. Settings `disabledSkills`, `skillDirectories`, `ignoredSkillsLocations`; `copilot skill add|list|enable|disable`. There is no project `.copilot/skills/`.

Agent Harbor delivery:

- `supports_skills()` returns `true`. The launcher writes each skill (including `--use-desktop-skill`'s `desktop-automation`) to `$COPILOT_HOME/skills/<name>/SKILL.md`, i.e. `<home>/.copilot/skills/<name>/SKILL.md`, the documented personal location under the `COPILOT_HOME` it sets.
- The Extensions translator's skill facet is supported at `.agents/skills/<name>/SKILL.md` relative to its root: a documented project location for a workspace root, and the documented personal `~/.agents/skills/` for a delivery home.

### Configuration concepts

Sources: <https://docs.github.com/en/enterprise-cloud@latest/copilot/reference/customization-cheat-sheet>, <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>, <https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/invoke-custom-agents>, checked 2026-12-04.

- **Settings:** `~/.copilot/settings.json` (JSONC; `$COPILOT_HOME/settings.json`) holds user settings; `config.json` keeps only internal state such as stored tokens and trusted folders. Repository settings are `.github/copilot/settings.json` and `.github/copilot/settings.local.json`. Notable keys: `model` (`auto` allowed), `effortLevel`, `defaultPermissionMode` (`manual`/`assisted`/`allow-all`), `defaultMode` (`interactive`/`plan`/`autopilot`), `sandbox.*`, `allowedUrls`/`deniedUrls`, `respectGitignore` (default true), `bashEnv`, `statusLine.command`, `theme`.
- **Instruction files** (merged together): `CLAUDE.md`, `GEMINI.md`, `AGENTS.md`, `.github/copilot-instructions.md`, `.github/instructions/**/*.instructions.md` and `.claude/rules/**/*.md` in the git root and the cwd; `~/.copilot/copilot-instructions.md`, `~/.copilot/instructions/**/*.instructions.md`; `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`. Scoped files use frontmatter `paths:` or `applyTo:`. `AGENTS.md`, `CLAUDE.md` and `copilot-instructions.md` support recursive `@path` imports. `--no-custom-instructions` disables them.
- **Commands:** no dedicated format. `.claude/commands/*.md` is read as a lower-priority alternative to skills; `.github/prompts/*.prompt.md` is not supported in the CLI.
- **Custom agents:** `*.agent.md` files; the ID comes from the path. Order: `~/.copilot/agents/` (highest) > `.github/agents/` (cwd up to the git root) > `.claude/agents/` > `--add-dir` > plugins > organisation. Frontmatter `description` (required), `name`, `tools` (default `["*"]`), `model`, `models[]`, `modelPolicy` (`preferred`/`required`), `reasoningEffort`, `mcp-servers`, `infer`, `include-custom-instructions`. Settings `subagents.{agents, disabledSubagents, maxConcurrency, maxDepth}`; `--agent <name>`.
- **Permissions:** `--allow-tool`/`--deny-tool` with `shell(git:*)`, `read(.env)`, `write(src/*.ts)`, `url(github.com)`, `memory`, `<server>(tool)`; deny always beats allow, even with `--allow-all`. Also `--allow-all-tools`, `--allow-all-paths`, `--allow-all-urls`, `--yolo`, `--available-tools`, `--excluded-tools`, `--allow-url`, `--deny-url`. Saved approvals go to `~/.copilot/permissions-config.json`.
- **Measured on 1.0.105** (2026-12-08, a session-private `COPILOT_HOME`, logged in through `GH_TOKEN`; the session's `events.jsonl` shows what reached the model):
  - A skill with `disable-model-invocation: true` in `$COPILOT_HOME/skills/<name>/` is listed by `copilot skill list`. Given as the interactive launch's prompt (`--interactive "/<name> src/lib.rs"`) it is invoked (`skill.invoked`, `trigger: user-invoked`), and the user turn carries the skill's text with `$ARGUMENTS` replaced. As the headless prompt (`--prompt`), the same line goes to the model as typed. A skill named like a built-in slash command never runs: `/review` started the built-in code-review agent, both headless and interactive.
  - `$COPILOT_HOME/agents/<name>.agent.md` (`name`, `description`, `tools: [view, grep]`) is offered to the model, which delegated to it through `task` (`agent_type: <name>`); the subagent ran with exactly `view` and `grep`.
  - `--deny-tool 'read(**/secret.txt)'` beside `--allow-all-tools` and `COPILOT_ALLOW_ALL=true` refused the model's `view` of `notes/secret.txt` ("Permission to run this tool was denied due to the following rules"). An unknown rule kind (`bogus(x)`) is accepted without an error.

### Known issues and quirks

- **Public preview**: Still in development, features may change
- **Subscription required**: Requires GitHub Copilot subscription
- **Windows**: native PowerShell support is experimental; WSL is recommended for stability
- **No JSON output**: JSON output format not supported (text only)
- **Deprecation note**: Replaces older `gh copilot` extension (being deprecated October 25, 2025)
- **Version compatibility**: Ensure Node.js ≥22 and npm ≥10 for stable operation
- **Platform support**: Available for macOS, Linux, Windows
- **Premium requests quota**: Each prompt consumes one premium request from monthly quota
- **API rate limits**: Subject to GitHub API rate limits and LLM provider limits
- **Model switching**: Different models may have different quota consumption rates
