<!-- cspell:words geminiignore geminicli argsPattern commandPrefix commandRegex denyMessage allowRedirection mcpName -->

# Gemini CLI — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

Gemini CLI is Google's official command-line interface for interacting with Gemini AI models, providing an AI-powered coding assistant with MCP support and experimental features.

- **Website**: <https://ai.google.dev/gemini-api>
- **GitHub**: <https://github.com/google-gemini//gemini-cli>
- **Documentation**: <https://github.com/google-gemini/gemini-cli/tree/main/docs>
- **Version**: 0.8.1 (as of this writing)

> **Replaced for free users.** Gemini CLI's documentation banner says it "was replaced by Antigravity CLI on June 18th, 2026" for unpaid-tier and Google One users, and that it "has not been optimized for Gemini 4 Argon" (<https://geminicli.com/docs/>, checked 2026-12-04). Paid and API-key users keep it; Agent Harbor keeps supporting it, and the replacement is specified in [AntiGravity.md](AntiGravity.md). The configuration below was checked against gemini-cli 0.68.0.

### Task start-up command

Gemini CLI can be started with a specific task prompt in several ways:

1. **Direct prompt (positional)**:

   ```bash
   gemini "Implement a user authentication system"
   ```

2. **Interactive session with initial prompt**:

   ```bash
   gemini --prompt-interactive "Start building a REST API"
   ```

3. **Non-interactive mode (deprecated -p flag)**:

   ```bash
   gemini -p "Generate unit tests for this function"
   ```

   Note: The `-p, --prompt` flag is deprecated and will be removed in a future version. Use positional prompts instead.

4. **With specific model**:

   ```bash
   gemini --model gemini-2.5-pro "Refactor this legacy code"
   ```

5. **With checkpointing enabled**:

   ```bash
   gemini --checkpointing "Implement feature X"
   ```

   Note: The `--checkpointing` flag is deprecated. Use the "general.checkpointing.enabled" setting in settings.json instead.

### Checkpointing (point-in-time restore of chat + filesystem)

Gemini CLI documents an official checkpointing feature to snapshot and restore state around tool execution. Enable with `--checkpointing` (or configure in settings); an experimental ACP mode (`--experimental-acp`) is also referenced in some materials.

- Scope: Filesystem snapshots (via a shadow history area) and conversation context associated with the checkpoint event; used to re‑propose the same tool call on restore.
- Enable: `--checkpointing` flag or settings. Some docs reference ACP for advanced behavior.
- Restore: Use `/restore <checkpoint>` to revert project files to the snapshot and restore the associated conversation context for that point. Intended for point‑in‑time recovery before an operation proceeds.
- Storage: Shadow git/history under `~/.gemini/` directory. Exact paths may vary by platform/build; consult current `gemini-cli` docs.
- Notes: Behavior and flags are evolving; verify against the installed version’s `--help` and official docs.

### Session continuation (conversation resume)

Separate from checkpoints, Gemini CLI materials describe saving and resuming chat state (e.g., via `/chat save` and `/chat resume`). This does not restore filesystem state by itself.

- Save/resume: `/chat save <tag>` then `/chat resume <tag>`
- Scope: Conversation history only; does not rewind files
- Storage paths: `~/.gemini/` directory

### How is the use of MCP servers configured?

Gemini CLI provides MCP server configuration through command-line options and management commands:

**Command-line options:**

- `--allowed-mcp-server-names <names>`: Comma or space-separated list of allowed MCP server names

**MCP management commands:**

- `gemini mcp add <name> <commandOrUrl> [args...]`: Add a server (stdio or URL-based)
- `gemini mcp remove <name>`: Remove a server
- `gemini mcp list`: List all configured MCP servers

**Configuration files:**

- MCP server configurations stored in `~/.gemini/settings.json`
- Configuration can be modified via `gemini mcp` commands or by editing settings.json directly
- See the [MCP Server Integration guide](https://github.com/google-gemini/gemini-cli/blob/HEAD/docs/tools/mcp-server.md) for setup instructions

**Environment variables:**

- No specific MCP-related environment variables documented in help screens

**Agent Harbor Implementation:**

Agent Harbor configures MCP servers programmatically through the `AgentLaunchConfig.mcp_servers` field. The implementation in `crates/ah-agents/src/gemini.rs` follows this approach:

1. **MCP Server Configuration Structure**: Each MCP server is defined with:
   - `name`: Server identifier
   - `transport_type`: One of `stdio`, `http`, or `sse`
   - `command`: Executable command (for stdio transport)
   - `args`: Command arguments (for stdio transport)
   - `url`: Server URL (for http/sse transports)
   - `env`: Environment variables for the server process
   - `headers`: HTTP headers (for http/sse transports)
   - `timeout`: Request timeout in milliseconds (default: 600,000ms = 10 minutes)

2. **Configuration File Integration**: When MCP servers are configured:
   - Server definitions are appended to the **session home's** `~/.gemini/settings.json` under the `mcpServers` key
   - Existing MCP servers in settings.json are preserved
   - New servers are added or update existing servers with the same name
   - A `trust` field is automatically set: `true` for non-interactive mode (bypasses tool confirmations), `false` for interactive mode
   - A launch that runs in the operator's own home has no session-private
     settings file (Shared-Agent-Configuration README § Delivery,
     `no-session-private-location`): Agent Harbor never writes MCP servers,
     or their `trust` flag, into the operator's real `~/.gemini/settings.json`,
     where they would outlive the session and run trusted in Gemini sessions
     it did not launch. Such a launch with MCP servers is refused with a
     message that names them and asks for an isolated home, as the MiniMax
     Code and ZCode launchers refuse the same request

3. **Gemini-Specific Field Mappings**:
   - **HTTP servers**: Use `httpUrl` field (Gemini-specific, not standard `url`)
   - **SSE servers**: Use `url` field
   - **Stdio servers**: Use `command`, `args`, `cwd` (working directory), and `env` fields

4. **Command-Line Integration**: Server activation is controlled via:

   ```bash
   gemini --allowed-mcp-server-names server1,server2,server3 [other args...]
   ```

   Only newly added/updated servers are included in the `--allowed-mcp-server-names` list, ensuring that pre-existing servers in settings.json are not automatically activated.

5. **Supported Transport Types**:
   - **stdio**: Local process communication via stdin/stdout
     - Requires: `command`, `args` (optional), `env` (optional)
     - Automatically includes: `cwd` (set to working directory), `trust`
     - Example: Node.js MCP servers, Python servers

   - **http**: HTTP-based communication
     - Requires: `url` (stored as `httpUrl` in settings.json)
     - Optional: `headers`, `timeout`, `trust`
     - Example: Remote REST API servers

   - **sse**: Server-Sent Events streaming
     - Requires: `url`
     - Optional: `headers`, `timeout`, `trust`
     - Example: Real-time event streaming servers

6. **Multiple Server Support**: The configuration supports multiple MCP servers simultaneously, each with different transport types and settings. All servers are merged into the same settings.json file.

This generates updated `~/.gemini/settings.json` with the new servers and launches Gemini with `--allowed-mcp-server-names filesystem,weather` to activate only these servers.

### Additional Command-Line Options

The following additional options are available (as of version 0.8.1):

**Sandbox options:**

- `-s, --sandbox`: Run in sandbox mode
- `--sandbox-image`: Sandbox image URI (deprecated, use settings.json)

**Tool control:**

- `--allowed-tools`: Array of tools that are allowed to run without confirmation

**UI options:**

- `--show-memory-usage`: Show memory usage in status bar (deprecated, use settings.json)
- `--screen-reader`: Enable screen reader mode for accessibility
- `-o, --output-format`: Set output format (choices: "text", "json")

**Development options:**

- `-d, --debug`: Run in debug mode

**Telemetry options** (all deprecated, use settings.json):

- `--telemetry`: Enable telemetry
- `--telemetry-target`: Set telemetry target (local or gcp)
- `--telemetry-otlp-endpoint`: Set OTLP endpoint for telemetry
- `--telemetry-otlp-protocol`: Set OTLP protocol (grpc or http)
- `--telemetry-log-prompts`: Enable/disable logging of user prompts
- `--telemetry-outfile`: Redirect telemetry output to file

**Proxy:**

- `--proxy`: Proxy for gemini client (deprecated, use settings.json)

**Legacy file inclusion:**

- `-a, --all-files`: Include ALL files in context (deprecated, use @ includes instead)

### Support for custom hooks

Gemini CLI runs command hooks configured under `hooks` in the system, user or project `settings.json` and in extensions (<https://geminicli.com/docs/hooks>, checked 2026-12-04):

- **Events:** `SessionStart`, `SessionEnd`, `BeforeAgent`, `AfterAgent`, `BeforeModel`, `AfterModel`, `BeforeToolSelection`, `BeforeTool`, `AfterTool`, `PreCompress`, `Notification`.
- **Shape:** `type: "command"` only, with `name` and `timeout` **in milliseconds** (default 60000). Tool events take a regex `matcher`. Exit code 2 blocks; a JSON `decision` on stdout also decides. Hooks see `GEMINI_PROJECT_DIR` and `CLAUDE_PROJECT_DIR`.
- **Trust:** project hooks are fingerprinted and run only in a trusted folder. `hooksConfig.enabled` (default on), `hooksConfig.disabled` and `hooksConfig.notifications` switch them.

`PreCompress` carries `trigger` (`manual` for `/compress`, `auto`) and fires before every automatic compression **check**, including the ones that compress nothing; there is no end hook. A completed compression is shown in the TUI as "Chat history compressed from X to Y tokens." (`/compress`) or "Context compressed from X% to Y%." (automatic), and emitted as the `chat_compressed` stream event. `/compress` takes no argument and there is no compression-prompt setting. See [Persistent Agents](../Persistent-Agents.md#bounding-an-accumulating-agent-compaction). Agent Harbor installs its compaction (`PreCompress`) and notification (`AfterTool`) hooks only into a session home's `settings.json`.

Other extensibility: MCP servers (`gemini mcp add|remove|list`, `--allowed-mcp-server-names`), extensions (`gemini extensions install|uninstall|list|update|enable|disable|link|new`, `-e, --extensions`, `-l, --list-extensions`) and `--include-directories`.

### Configuration concepts

Source pages under <https://geminicli.com/docs/>, checked 2026-12-04; settings keys confirmed in the installed 0.68.0 package (`packages/cli/src/config/settingsSchema.ts`).

- **Custom commands:** TOML files in `~/.gemini/commands/` and `.gemini/commands/` (project wins); `prompt` (required), `description`. `{{args}}` (shell-escaped inside `!{…}`); without it the arguments are appended after two newlines. `!{cmd}` needs confirmation; `@{path}` inlines files. `git/commit.toml` is `/git:commit`. Source: <https://geminicli.com/docs/cli/custom-commands>.
- **Instruction files:** `~/.gemini/GEMINI.md`, the workspace directories and their parents, and a just-in-time scan of the ancestors of accessed paths up to a trusted root. `context.fileName` (a string or an array, e.g. `["AGENTS.md","GEMINI.md"]`), `context.includeDirectories`, `context.discoveryMaxDirs`; `@file.md` imports. Source: <https://geminicli.com/docs/cli/gemini-md>.
- **Subagents:** Markdown with YAML frontmatter in `.gemini/agents/*.md` and `~/.gemini/agents/*.md`: `name`, `description` (required); `kind` (`local`/`remote`), `tools` (wildcards such as `mcp_*`), `mcpServers`, `model` (default `inherit`), `temperature`, `max_turns` (30), `timeout_mins` (10). `experimental.enableAgents` (default on), `agents.overrides.<name>.enabled`; `@name` forces one. Source: <https://geminicli.com/docs/core/subagents>.
- **Policy engine:** TOML rules in `~/.gemini/policies/*.toml` and the admin directories `/etc/gemini-cli/policies` and `/Library/Application Support/GeminiCli/policies`; workspace `.gemini/policies` is currently disabled. Each `[[rule]]` has `toolName`, `mcpName`, `subagent`, `argsPattern`, `commandPrefix` or `commandRegex`, `decision` (`allow`/`deny`/`ask_user`), `priority` (0–999), `modes`, `interactive`, `denyMessage`, `allowRedirection`. Approval modes are `default`, `auto_edit`, `yolo` and `plan` (`general.defaultApprovalMode`, `--approval-mode`). `tools.allowed` and `tools.exclude` (and `--allowed-tools`) are deprecated in favour of policies. Source: <https://geminicli.com/docs/reference/policy-engine>.
- **Ignore file:** `.geminiignore` at the project root (gitignore syntax); `context.fileFiltering.{respectGitIgnore, respectGeminiIgnore, customIgnoreFilePaths}`. Source: <https://geminicli.com/docs/cli/gemini-ignore>.
- **Settings layers:** system defaults < `~/.gemini/settings.json` < `.gemini/settings.json` < `/etc/gemini-cli/settings.json`. Environment from `.gemini/.env` and `~/.gemini/.env`; `advanced.excludedEnvVars`. Source: <https://geminicli.com/docs/reference/configuration>.

### Credentials

Gemini CLI supports multiple authentication methods (as of version 0.8.1):

**Authentication methods:**

1. **USE_GEMINI** (Direct Gemini API):
   - Requires: `GEMINI_API_KEY` environment variable
   - Get your API key from: <https://aistudio.google.com/apikey>
   - Simplest method for direct Gemini API access

2. **USE_VERTEX_AI** (Vertex AI):
   - Option A: Project-based authentication
     - Requires: `GOOGLE_CLOUD_PROJECT` and `GOOGLE_CLOUD_LOCATION` environment variables
     - Uses Application Default Credentials (ADC) from gcloud
   - Option B: Express mode
     - Requires: `GOOGLE_API_KEY` environment variable

3. **LOGIN_WITH_GOOGLE**:
   - Interactive OAuth flow
   - Authenticates via Google account login

4. **CLOUD_SHELL**:
   - Automatically used when running in Google Cloud Shell environment
   - No additional configuration required

**Environment variables:**

- `GEMINI_API_KEY`: Gemini API key (for direct Gemini API access)
- `GOOGLE_API_KEY`: Google API key (for Vertex AI express mode)
- `GOOGLE_CLOUD_PROJECT`: GCP project ID (for Vertex AI)
- `GOOGLE_CLOUD_LOCATION`: GCP region (for Vertex AI, e.g., "us-central1")

**Configuration storage:**

- **Settings directory**: `~/.gemini/` (all platforms: Linux, macOS, Windows)
  - Main config file: `~/.gemini/settings.json`
  - MCP server configurations also stored here
- **OAuth tokens**: Stored in `~/.gemini/` directory when using LOGIN_WITH_GOOGLE
- **.env files**: Supported for environment variable configuration (no reload needed)

**Subscription-backed headless credential (AH).** Google/Gemini offers **no minted subscription
token**: the CLI (and the consumer terminal agent, Antigravity) reuses a **cached Google OAuth
login**, and Google binds _browser_ sessions with **DBSC** (device-bound). AH therefore treats the
Gemini sign-in as **escalation-first** — a headed, human-assisted login, and no browser-session
migration. The OAuth login itself is portable: Google refresh tokens do not rotate on refresh and
stay valid until revoked or unused for six months
([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)),
so an imported `oauth_creds.json` is a shareable credential that `ah credentials push` syncs
without `--include-rotating`
([Credential-Automation.md](../Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)).
(`GEMINI_API_KEY` / Vertex are the static-key exceptions.) Cross-agent comparison:
[Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md).

**Where the login lives and how it refreshes** (read from the open-source tree at
0.65.0-nightly, `packages/core/src/code_assist/oauth2.ts`, and the installed 0.64.0 and
0.40.1; observed with both binaries). The login is `$GEMINI_CLI_HOME/.gemini/oauth_creds.json`
(`GEMINI_CLI_HOME` defaults to `HOME`): `google-auth-library`'s `Credentials`
(`access_token`, `refresh_token`, `expiry_date` in milliseconds, `scope`, `token_type`,
`id_token`), written `0600`. No OS keyring is used for it unless
`GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true` selects an encrypted file instead; the cached
account e-mail is `.gemini/google_accounts.json`. At start Gemini CLI checks the stored
access token with `POST https://oauth2.googleapis.com/tokeninfo` (a failure discards the
login and starts the interactive sign-in), refreshes five minutes before `expiry_date`
with a form-encoded `refresh_token` grant to `https://oauth2.googleapis.com/token` carrying
its public installed-app client id (`681255809395-…`) and the client secret its source
embeds, and looks up `GET https://www.googleapis.com/oauth2/v2/userinfo` when it has no
cached account. Its model traffic on this login is Code Assist,
`https://cloudcode-pa.googleapis.com/v1internal:<method>` (`loadCodeAssist`,
`onboardUser`, `listExperiments`, `retrieveUserQuota`, `streamGenerateContent?alt=sse`,
…; `CODE_ASSIST_ENDPOINT` / `CODE_ASSIST_API_VERSION` override it). The auth type is
`security.auth.selectedType` of `settings.json` (`oauth-personal`, `gemini-api-key`,
`vertex-ai`, …), else the environment (`GOOGLE_GENAI_USE_GCA`, `GOOGLE_GENAI_USE_VERTEXAI`,
`GOOGLE_GEMINI_BASE_URL`, `GEMINI_API_KEY`, `CLOUD_SHELL` / `GEMINI_CLI_USE_COMPUTE_ADC`).
The API key goes to `generativelanguage.googleapis.com` in `x-goog-api-key`. Gemini CLI is a
Node program: it honours `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS`.

**Through the remote LLM proxy** (decision Q48): both an API key and the Google login are
served; the device's Gemini CLI runs with a placeholder `oauth_creds.json` in a
session-scoped home, and the proxy refreshes the real login itself
([Remote-LLM-Proxy-Google-Logins.md § Gemini CLI](../Remote-LLM-Proxy-Google-Logins.md#gemini-cli)).

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.gemini/oauth_creds.json` and `google_accounts.json` (the Google login); first-run state `settings.json` `security.auth.selectedType: oauth-personal`, which Gemini CLI's own sign-in writes. **Routing:** `HTTPS_PROXY` + `NODE_EXTRA_CA_CERTS`; Code Assist answered by `llm-api-proxy test-server`. **Sessions:** `gemini --skip-trust -p` (headless runs refuse an untrusted folder; the flag trusts it for that session only) and the TUI (its folder-trust screen answered).

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/gemini.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions        | native-file, 503                | native-file, 401       | native-file, next turn |
| --------------- | ------------------------------- | ---------------------- | ---------------------- |
| 0.40.1          | kept A (4 retries)              | no retry (turn failed) | kept A                 |
| 0.54.0 – 0.64.0 | kept A (2 retries), turn failed | no retry (turn failed) | kept A                 |

| Versions | ui-login, 503      | ui-login, 401          |
| -------- | ------------------ | ---------------------- |
| 0.40.1   | kept A (4 retries) | no retry (turn failed) |
| 0.59.0   | kept A (4 retries) | no retry (turn failed) |
| 0.64.0   | kept A (4 retries) | no retry (turn failed) |

Measured 2026-10-26.

**What the runs show:**

- Gemini CLI memoizes its OAuth client (`getOauthClient`): no version re-reads the file for a retry, after a `401` (the turn fails), or for the next turn. Its back-off between retries of a `503` is long: from 0.54.0 the 150 s run ends after two retries, before the turn would ("turn failed" in the table).
- **UI login** (`/auth` while the turn is pending): no dialog opens over the pending turn.
- **Second-session login:** none outside the TUI. **Programmatic:** only ACP `authenticate`; not measured.

**Selected strategy:** Every measured version: **M6** (proxy-side substitution).

**Needs a real test account:** The Google sign-in of `/auth`.

### Agent Harbor Output Options Mapping

Gemini CLI has partial support for different output modes with known issues.

| AH Option                     | Values      | Gemini CLI Option                  | Notes                                      |
| ----------------------------- | ----------- | ---------------------------------- | ------------------------------------------ |
| `--output-format=text`        | text        | (default)                          | Full TUI with live updates                 |
| `--output-format=basic-text`  | basic-text  | Not supported                      | Fallback to text                           |
| `--output-format=json`        | json        | `-o json` / `--output-format json` | JSON at completion (buggy)                 |
| `--output-format=stream-json` | stream-json | Not yet implemented                | Issue #8203 open                           |
| `--non-interactive`           | -           | `-p` / `--prompt` (deprecated)     | Non-interactive mode, exits after response |

**Non-Interactive Mode:**

Gemini CLI supports non-interactive execution via the `-p` / `--prompt` flag (deprecated):

```bash
gemini -p "Generate unit tests for this function"
gemini "Your prompt here"  # Positional argument (recommended)
```

In this mode, Gemini CLI:

- Executes the prompt and prints the response to stdout
- Exits after completing the response (no follow-up prompts)
- Suitable for scripting, CI/CD pipelines, and automation

**Note:** The `-p` / `--prompt` flag is deprecated. Use positional prompts instead:

```bash
gemini "Your prompt here"
```

**Supported Combinations:**

| Agent TUI Style | Output Format | Output Flavor | Supported | Gemini CLI Args         | Fallback        |
| --------------- | ------------- | ------------- | --------- | ----------------------- | --------------- |
| animated        | text          | native        | ✓         | (default)               | -               |
| basic           | text          | native        | ✗         | -                       | animated        |
| non-interactive | text          | native        | ✓         | `"prompt"` (positional) | -               |
| animated        | json          | native        | ~         | `-o json`               | text (if buggy) |
| basic           | json          | native        | ✗         | -                       | animated + json |
| non-interactive | json          | native        | ~         | `"prompt" -o json`      | text (if buggy) |
| animated        | stream-json   | native        | ✗         | -                       | json or text    |
| basic           | stream-json   | native        | ✗         | -                       | json or text    |
| non-interactive | stream-json   | native        | ✗         | -                       | json or text    |
| \*              | \*            | ah            | ~         | Normalized by AH        | text parsing    |

Notes:

- Gemini CLI has limited TUI style support (no basic mode without non-interactive)
- Non-interactive mode via positional prompt argument (deprecated `-p` flag)
- JSON output (`-o json`) has reported bugs where response contains markdown-wrapped JSON (Issue #9009, #11184)
- Stream-JSON support requested in Issue #8203 but not yet implemented
- Output flavor `ah` requires Agent Harbor to parse potentially buggy JSON or text output
- Use `--strict-output-spec` to fail instead of falling back

### Model Selection

Gemini CLI currently supports a limited set of models:

**Available Models:**

- `gemini-2.5-pro` (default, requires API key or may downgrade to Flash)
- `gemini-2.5-flash` (used when quota limits apply)

**Selection Methods:**

1. **Interactive `/model` command**: Type `/model` during a session (added Nov 5, 2025)
2. **CLI `--model` flag**: Specify model at launch (e.g., `gemini --model gemini-2.5-flash`)
3. **Environment variable**: Set `GEMINI_MODEL` in your environment
4. **Settings file**: Configure in `~/.gemini/settings.json`

**Important Notes:**

- Free tier users may be automatically downgraded to `gemini-2.5-flash` due to quota limits
- The `/model` command does NOT override models used by sub-agents
- Using `--model auto` (default) lets Gemini select based on task complexity

**Programmatic Model Discovery:**

Gemini CLI doesn't provide a model listing API. Agent Harbor uses:

- Known model list from Google documentation
- Query Vertex AI model catalog (for enterprise users)

**Agent Harbor Integration:**

```bash
# List available models for Gemini
ah agent models --agent gemini

# Start with specific model
ah agent start --agent gemini --model gemini-2.5-pro
```

### Skill Files

Gemini CLI reads Agent Skills (`<name>/SKILL.md`) from extensions, the user tier (`~/.gemini/skills/`, `~/.agents/skills/`) and the workspace tier (`.gemini/skills/`, `.agents/skills/`). The workspace beats the user tier; within a tier `.agents` beats `.gemini`. Each skill's name and description go into the system prompt, and the model activates one through the `activate_skill` tool with the user's consent. `skills.enabled` (default `true`) and `skills.disabled` control them; `gemini skills install|list|uninstall` manages them. Source: <https://geminicli.com/docs/cli/skills>, checked 2026-12-04; the locations and the default were confirmed in the installed 0.68.0 package (`Storage.getUserSkillsDir()` = `~/.gemini/skills`, `Storage.getUserAgentSkillsDir()` = `~/.agents/skills`, `skills.enabled` default `true`).

Agent Harbor delivery:

- `supports_skills()` returns `true`. For an Agent Harbor-owned session home the launcher writes each skill (including `--use-desktop-skill`'s `desktop-automation`) to `<session home>/.gemini/skills/<name>/SKILL.md`. On a launch that uses the operator's own home it writes nothing and logs a warning: the only user-level location is the operator's real `~/.gemini`, and a skill written there would outlive the session (Shared Agent Configuration's `no-session-private-location` rule, [README.md § Delivery](../Shared-Agent-Configuration/README.md#delivery-where-translated-artifacts-go)).
- The Extensions translator's skill facet is supported at `.agents/skills/<name>/SKILL.md` relative to its root (the workspace tier for a workspace root, the user tier for a delivery home). Its MCP facet is supported through the launcher's `settings.json` `mcpServers` merge (§ How is the use of MCP servers configured?).

### Known Issues

- **Experimental status**: Many features are marked as experimental (ACP mode, some extensions)
- **Authentication required**: Requires either Gemini API key (`GEMINI_API_KEY`) or Vertex AI credentials
- **Network dependency**: Requires internet access for Gemini API communication
- **Rate limiting**: Subject to Google's API rate limits and quotas
- **Checkpoint stability**: Checkpointing feature may have stability issues in complex scenarios
- **MCP compatibility**: MCP server compatibility may vary
- **JSON output bugs**: `--output-format json` may return JSON wrapped in markdown code blocks
- **Deprecated flags**: Several command-line flags are deprecated in favor of settings.json configuration:
  - `--prompt` (use positional arguments)
  - `--checkpointing` (use settings.json)
  - `--yolo` (use `--approval-mode yolo`)
  - `--telemetry` flags (use settings.json)
  - `--proxy` (use settings.json)
  - `--sandbox-image` (use settings.json)
  - `--all-files` (use @ includes in the application)
  - `--show-memory-usage` (use settings.json)

## Session store layout

Gemini CLI saves chats under `~/.gemini/tmp/<project>/` (`$GEMINI_DIR`
replaces `~/.gemini`). In the structural survey of the fleet's stores on
2026-10-22 (Gemini CLI 0.64.0, file names only), a project directory held
the following:

```
~/.gemini/tmp/<project>/.project_root                     # the project's path, one line
~/.gemini/tmp/<project>/logs.json                         # the prompt log, beside saved chats
~/.gemini/tmp/<project>/checkpoint-<tag>.json             # a `/chat save <tag>` copy
~/.gemini/tmp/<project>/chats/session-<timestamp>-<id>.jsonl
~/.gemini/tmp/<project>/chats/session-<timestamp>-<id>.json   # before 0.4x
```

Gemini CLI writes `.project_root` for every project directory it creates,
whether or not a chat is ever saved. Most project directories on the fleet
hold nothing else. Such a directory holds no session. Session discovery
reads only `chats/session-*.jsonl` and `chats/session-*.json`
(Federated-Session-Search.md §4), and `ah session-file audit` counts each
file that is no session under its reason (`non_session_store_file` in
`crates/ah-agents/src/session_watchers/store_layout.rs`), so a store of
such files alone reports no session and no failure:

- `.project_root`: `not-a-session:project-root-marker`.
- `logs.json`: `not-a-session:prompt-log`. An array of
  `{sessionId, messageId, type, message, timestamp}`, one entry per prompt
  the user sent in the project, for the input box's history (`Logger`,
  `packages/core/src/core/logger.ts`). Each prompt is also a `user` message
  of its session file.
- `checkpoint-<tag>.json`: `not-a-session:chat-checkpoint`. The model history
  (`Content[]`) of a conversation that `/chat save <tag>` copied, for
  `/chat resume <tag>`; it has no session identity, and the conversation is
  its session file.

**Before 0.4x** a session was one `chats/session-<timestamp>-<id>.json`
document, a `ConversationRecord` (`sessionId`, `projectHash`, `startTime`,
`lastUpdated`, `messages[]`, optional `summary`, `directories`, `kind`),
rewritten whole on every change. Two such files (November 2025) are on m4.
The reader converts it as its JSONL successor: the metadata without
`messages` is the header, then each message is a record
(`legacy_session_document_records` in
`crates/ah-agents/src/session_watchers/gemini.rs`), which the audit accounts
for as lines. Resuming such a session, a later Gemini CLI copies the document
into `<same name>.jsonl` beside it and appends there from then on, leaving
the document in place (`ChatRecordingService.initialize`); the audit then
reads the `.jsonl` and counts the document as `duplicate-copy`.

### Session file records

A `session-*.jsonl` is an append-only log that Gemini CLI replays to rebuild
the conversation (`loadConversationRecord` in
`packages/core/src/services/chatRecordingService.ts`; record types in
`chatRecordingTypes.ts`, 0.64.0). The reader (`GeminiRecordReader`) tells the
records apart in Gemini CLI's own order, keeps what it converted of each
message, and gives each record that converts to no event a documented reason
(`GeminiNoEventReason`; `ah session-file audit` counts such a record as
`ignored`, with `reason=<name>`):

| Record                                                                    | Converts to                                                                                                                                                     | No-event reason   |
| ------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| first line: `{sessionId, projectHash, startTime, lastUpdated, kind}`      | session header                                                                                                                                                  |                   |
| `{"id", "type":"user", "content"}`                                        | user message                                                                                                                                                    | `empty-message`   |
| `{"id", "type":"gemini", "content", "toolCalls"[], "tokens", "thoughts"}` | agent message, then a tool use and its result per call                                                                                                          | `empty-message`   |
| a message record whose `id` is in the history                             | only what it adds (a changed text, a new call, a result); Gemini CLI appends a message again when it adds its tokens or calls                                   | `message-update`  |
| `{"id", "type":"info"\|"warning"\|"error", "content"}`                    | nothing: a UI notice (a cancelled request, an API error), left out of resumed history by Gemini CLI too                                                         | `notice`          |
| `{"$set": {...}}`                                                         | nothing: metadata (`lastUpdated` after every message, `summary`, `directories`, `memoryScratchpad`); a pre-0.4x `messages` checkpoint converts its new messages | `metadata-update` |
| `{"$patch": {updates, removeIds, orderIds}}`                              | an `Unknown` marker: a history-sync rewrite (tool-output masking, compression); the originals already converted in full; a first result for a call converts     | `history-rewrite` |
| `{"$rewindTo": "<id>"}`                                                   | an `Unknown` marker: the rewound turns happened and stay in the archive; the marker says where the resumed history was cut                                      | `rewind`          |

A rewind, a patch's `removeIds` and a `$set` full-history checkpoint drop
messages from the history Gemini CLI resumes, as `loadConversationRecord`
does; the reader drops them from what it remembers too, so a message Gemini
CLI appends later under such an id (its history sync re-adding a turn)
converts in full rather than as an update. The rewind and rewrite markers
are carried as `Unknown` events with their raw line, as Codex's
`thread_rolled_back` is (Native-Session-Migration.md, "Records not converted
by design"), so the archive keeps where the resumed history diverges from
the recorded one.

The fleet audit (FSA2m class M11) reported the `$set` records as a
`<no-discriminant>` object with a redacted key, because the redaction took
`$set` for an identifier; on m4 they were 24 of the 11 sessions' 59 records,
with 4 `info` and 1 `error` notices.

## Findings — Session File Experiments (2025-10-28)

**Note**: This section has been updated to reflect current version 0.8.1 findings.

- Tooling: `docs/research/Tools/SessionFileExperiments/gemini.py` runs a minimal session (pexpect‑only) and attempts `--checkpointing`.
- Storage (observed on this machine): No new files were created under `~/.gemini/` during a short run. It is possible the installed version only persists checkpoints when edits occur or when a restore point is explicitly created.
- Recommendation: Run with `--checkpointing` in a repo and approve an edit tool so a file actually changes; then inspect recent files under `~/.gemini/` directory, including shadow history. Use `list_recent.py` to surface recent writes.

How to produce session/checkpoint files (recommended procedure):

- Start in a writable project directory.
- Run: `gemini --checkpointing --approval-mode yolo`
- Prompt: "Create a file named `experiment.tmp` with one line, then append another line and print the file."
- Wait for edits to complete; then run `/stop`.
- Inspect recent files under `~/.config/gemini-cli` and `~/.local/share/gemini` and in the project’s VCS metadata for shadow history. Use `docs/research/Tools/SessionFileExperiments/list_recent.py`.
