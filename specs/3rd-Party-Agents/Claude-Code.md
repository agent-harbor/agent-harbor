<!-- cspell:words claudeMdExcludes keybindings opusplan Elicitation outputStyle -->

# Claude Code — Integration Notes

## Overview

Claude Code is Anthropic's official command-line interface for interacting with Claude, providing an AI-powered coding assistant with MCP (Model Context Protocol) support.

- **Website**: <https://docs.anthropic.com/en/docs/agents-and-tools/claude-code>
- **Documentation**: <https://docs.anthropic.com/en/docs/agents-and-tools/claude-code/overview>
- **GitHub**: <https://github.com/anthropics/claude-code>
- **Version**: 1.0.98 (as of this writing)

### Task start-up command

Claude Code can be started with a specific task prompt in several ways:

1. **Direct prompt**:

   ```bash
   claude "Implement a REST API endpoint for user management"
   ```

2. **Interactive session with prompt**:

   ```bash
   claude --continue "Continue working on the authentication system"
   ```

3. **Resume specific session**:

   ```bash
   claude --resume <session-id>
   ```

4. **Non-interactive mode** (for automation):

   ```bash
   claude --print "Generate unit tests for this function"
   ```

5. **With specific model**:
   ```bash
   claude --model sonnet "Refactor this legacy code"
   ```

### How to skip the initial onboarding screens on first launch of the agent?

To bypass Claude Code's initial onboarding and authentication prompts (essential for automated testing and programmatic integration), you need to set up a minimal configuration in the agent's HOME directory:

1. **Create `.claude.json` file** in HOME directory with comprehensive configuration to skip onboarding:

   ```json
   {
     "numStartups": 2,
     "installMethod": "unknown",
     "autoUpdates": false,
     "customApiKeyResponses": {
       "approved": ["sk-your-api-key"],
       "rejected": []
     },
     "promptQueueUseCount": 3,
     "cachedStatsigGates": {
       "tengu_disable_bypass_permissions_mode": false,
       "tengu_use_file_checkpoints": false
     },
     "firstStartTime": "2025-09-23T00:00:00.000Z",
     "userID": "",
     "projects": {
       "/path/to/project": {
         "allowedTools": [],
         "history": [
           {
             "display": "print the current time",
             "pastedContents": {}
           }
         ],
         "mcpContextUris": [],
         "mcpServers": {},
         "enabledMcpjsonServers": [],
         "disabledMcpjsonServers": [],
         "hasTrustDialogAccepted": true,
         "projectOnboardingSeenCount": 0,
         "hasClaudeMdExternalIncludesApproved": true,
         "hasClaudeMdExternalIncludesWarningShown": true,
         "hasCompletedProjectOnboarding": true,
         "lastTotalWebSearchRequests": 0,
         "lastCost": 0,
         "lastAPIDuration": 15,
         "lastToolDuration": 0,
         "lastDuration": 13312,
         "lastLinesAdded": 0,
         "lastLinesRemoved": 0,
         "lastTotalInputTokens": 0,
         "lastTotalOutputTokens": 0,
         "lastTotalCacheCreationInputTokens": 0,
         "lastTotalCacheReadInputTokens": 0,
         "lastSessionId": "9fdef27f-462a-4c46-ae37-7623a8b1d951"
       }
     },
     "sonnet45MigrationComplete": true,
     "changelogLastFetched": 1727040000000,
     "shiftEnterKeyBindingInstalled": true,
     "hasCompletedOnboarding": true,
     "lastOnboardingVersion": "1.0.98",
     "hasOpusPlanDefault": false,
     "lastReleaseNotesSeen": "1.0.98",
     "hasIdeOnboardingBeenShown": {
       "cursor": true
     },
     "isQualifiedForDataSharing": false
   }
   ```

2. **Set environment variables** to provide API credentials and skip interactive prompts:

   ```bash
   export ANTHROPIC_API_KEY="your-api-key"
   export ANTHROPIC_BASE_URL="http://127.0.0.1:18080"  # For custom API server
   export HOME="/path/to/custom/home"  # For isolated testing

   # Launch Claude Code
   claude --dangerously-skip-permissions "Your prompt here"
   ```

**Key flags for automation:**

- `--dangerously-skip-permissions`: Bypass file operation permission prompts
- `--print`: Non-interactive output mode (prints results without TUI)
- `--yes`: Automatically confirm prompts (when supported)

**Note:** The `--dangerously-skip-permissions` flag should only be used in controlled testing environments, as it allows Claude to execute file operations without user confirmation.

**A launch with a tool allow-list does not bypass permissions.** When a task
sets `allowedTools` ([REST-Service/API.md](../REST-Service/API.md), "Per-task
tool allow-list"; `ah agent start --allowed-tools`), the launcher drops
`--dangerously-skip-permissions` and starts Claude Code with `--tools <the
built-ins the list names>` (an `Edit(...)` rule also makes `Write` exist, since
Claude Code checks `Write` against `Edit` rules), every entry as an allow rule in
the process `--settings` document with `"defaultMode": "dontAsk"`,
`--permission-mode dontAsk`, `--setting-sources ""` and `--strict-mcp-config`.
`--setting-sources ""` matters: allow rules from every settings source are
merged, so without it a user-level `permissions.allow` of `Write` let a session
bounded to `Edit(./report/**)` write outside `report/` (measured with Claude
Code 2.1.310). `--strict-mcp-config` keeps every MCP server but the session's own
`--mcp-config` out. Measured with Claude Code 2.1.310, with the caller's own home
(`--home-isolation host`): a server in its `~/.claude.json` user scope and one in
the repository's `.mcp.json` reached a session launched with neither
`--setting-sources ""` nor `--strict-mcp-config`, and neither reached it with
either flag alone, so the two are independent layers for MCP servers. Passthrough options that could
widen the list are refused (`ClaudeToolAllowList` in
`crates/ah-agents/src/claude.rs`).

**MCP servers of a task's Extensions** reach Claude Code through the session's
own `--mcp-config` file under its home, never through a `.mcp.json` written into
the workspace (`extensions_translate::launch_mcp_delivery`; [Extensions.md](../Extensions.md)
"Per-Agent Translation").

### Checkpointing (point-in-time restore of chat + filesystem)

Claude Code does not provide an official checkpointing mechanism that restores both chat and filesystem state to a specific moment in time. There is no built‑in facility to create file‑system snapshots or to roll back workspace changes via a checkpoint identifier.

- Scope: Chat only (see Session continuation below). No filesystem restore.
- Granularity: N/A (no checkpoints for files). No per‑step file snapshots.
- Restore semantics: N/A for filesystem. Conversation can be resumed, but not rewound to an arbitrary message boundary.

### Session continuation (conversation resume)

Claude Code supports resuming conversations across sessions. This is distinct from checkpointing and does not restore filesystem state.

- **Session resumption**: Use `--resume [sessionId]` to continue from a previous conversation
- **Continue mode**: `--continue` resumes the most recent conversation in the current directory
- **Fork on resume**: `--fork-session` with `--resume <sessionId>` or `--continue` copies the history into a new session ID instead of appending to the original, which is left unchanged. This is the native fork [Persistent Agents](../Persistent-Agents.md#how-a-fork-is-made) prefers for Claude Code.
- **Session IDs**: Each conversation has a unique session ID. `--session-id <uuid>` chooses the ID of a new conversation; resumption is by `--resume <sessionId>`
- **Automatic session tracking**: Conversations are automatically saved and can be resumed
- **Granularity**: No documented way to resume or fork at an arbitrary message/tool step inside a session; a fork starts from the end of the resumed history. The undocumented `--resume-session-at <entry uuid>` (accepted by 2.1.272, absent from `--help`) ends the resumed history at that transcript entry; Agent Harbor uses it only to fork a parent with a turn in flight at its latest completed turn, and the fork tests exercise it (`e2e_agent_fork_while_parent_busy`)

Evidence for `--fork-session`: `claude --help` of Claude Code 2.1.280 (2026-10-11) documents it as "When resuming, create a new session ID instead of reusing the original (use with --resume or --continue)", and `--session-id` as "Use a specific session ID for the conversation". The 2026-08-24 Anthropic prompt-cache experiment created two children of one base session with `--resume <base> --fork-session` under Claude Code 2.1.220 and found one base history and two full child histories on disk ([Anthropic Active-Proxy Evidence](../../docs/research/Active-Proxy/Anthropic.md)). The per-agent fork tests of the Enabled Practices plan (EP10) measured on 2.1.272 that the fork's first request, with `--no-session-persistence` added, reproduces the parent's last request prefix, and that a reconstructed session file does not ([Prompt Caching → Measured Fork Matrix](Prompt-Caching.md#measured-fork-matrix)).

### Where are chat sessions stored?

- Claude Code writes conversation transcripts to per‑project storage; hook inputs expose an absolute `transcript_path` pointing to a JSONL transcript file (example shape: `~/.claude/projects/<project-id>/<session-id>.jsonl`). Exact locations may vary by OS and configuration.
- `<project-id>`: An internal identifier that maps to the current project context (often derived from the working directory or internal project registry). It is not user‑set; infer it empirically by starting a short session and inspecting the parent directory of `transcript_path`.

Empirical steps to determine `<project-id>` and validate trimming:

- Start a minimal session in this repo (e.g., ask Claude to list repo files) and enable `--debug` to surface paths in logs.
- Add a simple `PostToolUse` hook that prints its input JSON to a temp file to capture `transcript_path`.
- Inspect the path to extract `<project-id>` and `<session-id>`. Back up the transcript, trim a trailing message block, and resume to observe behavior.

### What is the format of the persistent chat sessions?

- Conversation history is persisted as line‑delimited JSON (JSONL) transcripts. While it is technically possible to trim transcripts, there is no documented, supported procedure to manually edit transcripts for partial restores; prefer built‑in resume options.

### How is the use of MCP servers configured?

Claude Code provides comprehensive MCP server configuration through multiple methods:

**Command-line options:**

- `--mcp-config <configs...>`: Load MCP servers from JSON files or strings (space-separated)
- `--strict-mcp-config`: Only use MCP servers from --mcp-config, ignoring all other MCP configurations
- `--mcp-debug`: [DEPRECATED] Enable MCP debug mode (shows MCP server errors)
- `--settings <file-or-json>`: Load session-specific settings including MCP configuration

**MCP management commands:**

- `claude mcp serve`: Start the Claude Code MCP server
- `claude mcp add <name> <commandOrUrl> [args...]`: Add a server (stdio or URL-based)
- `claude mcp remove <name>`: Remove an MCP server
- `claude mcp list`: List configured MCP servers
- `claude mcp get <name>`: Get details about an MCP server
- `claude mcp add-json <name> <json>`: Add an MCP server with a JSON string
- `claude mcp add-from-claude-desktop`: Import MCP servers from Claude Desktop (Mac and WSL only)
- `claude mcp reset-project-choices`: Reset all approved and rejected project-scoped (.mcp.json) servers

**Configuration files:**

- Project-specific: `.mcp.json` files for project-scoped MCP configurations
- Global MCP server configurations stored in Claude Code's configuration directory

**Environment variables:**

- No specific MCP-related environment variables documented in help screens

**Agent Harbor Implementation:**

Agent Harbor configures MCP servers programmatically through the `AgentLaunchConfig.mcp_servers` field. The implementation in `crates/ah-agents/src/claude.rs` follows this approach:

1. **MCP Server Configuration Structure**: Each MCP server is defined with:
   - `name`: Server identifier
   - `transport_type`: One of `stdio`, `http`, or `sse`
   - `command`: Executable command (for stdio transport)
   - `args`: Command arguments (for stdio transport)
   - `url`: Server URL (for http/sse transports)
   - `env`: Environment variables for the server process
   - `headers`: HTTP headers (for http/sse transports)
   - `timeout`: Request timeout in milliseconds

2. **Configuration File Generation**: When MCP servers are configured:
   - A JSON configuration file is written to `<home_dir>/mcp-config.json`
   - The file contains all server definitions in Claude Code's expected format
   - Transport-specific fields are included based on the `transport_type`

3. **Command-Line Integration**: The configuration is passed to Claude Code via:

   ```bash
   claude --mcp-config <home_dir>/mcp-config.json [other args...]
   ```

4. **Supported Transport Types**:
   - **stdio**: Local process communication via stdin/stdout
     - Requires: `command`, `args` (optional), `env` (optional)
     - Example: Node.js MCP servers, local file system servers

   - **http**: HTTP-based communication
     - Requires: `url`, `headers` (optional), `timeout` (optional)
     - Example: Remote REST API servers

   - **sse**: Server-Sent Events streaming
     - Requires: `url`, `headers` (optional), `timeout` (optional)
     - Example: Real-time event streaming servers

5. **Multiple Server Support**: The configuration supports multiple MCP servers simultaneously, each with different transport types and settings.

This generates an `mcp-config.json` file that Claude Code consumes via the `--mcp-config` flag, enabling seamless integration of MCP servers without requiring manual configuration.

### Support for custom hooks

**YES, Claude Code supports custom hooks for the Agent Time Travel feature!** Claude Code has a comprehensive hook system that allows executing custom commands after every agent step (tool use).

#### Hook Configuration

Hooks are configured through settings files with the following hierarchy:

- `~/.claude/settings.json` - User global settings
- `.claude/settings.json` - Project-specific settings
- `.claude/settings.local.json` - Local project settings (not committed)
- Enterprise managed policy settings

#### Session-Specific Hook Configuration

**Yes, hooks can be enabled for particular sessions using the `--settings` option:**

```bash
# Use session-specific settings file
claude --settings /path/to/session-hooks.json "Start coding session"

# Or use inline JSON
claude --settings '{"hooks":{"PostToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"echo \"Tool executed\" >> /tmp/agent-log.txt"}]}]}}' "Start session"
```

#### Hook Events for Time Travel

The most relevant hook event for Agent Time Travel is `PostToolUse`:

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "*",
        "hooks": [
          {
            "type": "command",
            "command": "$CLAUDE_PROJECT_DIR/.claude/hooks/time-travel-log.sh",
            "timeout": 30
          }
        ]
      }
    ]
  }
}
```

#### Available Hook Events

The hooks reference lists 34 events (<https://code.claude.com/docs/en/hooks>, checked 2026-12-04 against Claude Code 2.1.322). They include `SessionStart`, `SessionEnd`, `Setup`, `UserPromptSubmit`, `UserPromptExpansion`, `Stop`, `StopFailure`, `PreToolUse`, `PermissionRequest`, `PermissionDenied`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `SubagentStart`, `SubagentStop`, the `Task*` events, `Notification`, `InstructionsLoaded`, `ConfigChange`, `CwdChanged`, `FileChanged`, the `Worktree*` events, `PreCompact`, `PostCompact`, `PreModelSwitch`, `PostModelSwitch` and the `Elicitation*` events; the reference page is the authoritative list. `PostToolUse` is the one Agent Time Travel uses.

Hooks are configured under `hooks` in user, project, local or managed settings, in a plugin's `hooks/hooks.json`, and in skill and subagent frontmatter. Handler types are `command` (with an `args` exec form), `http`, `prompt`, `agent` and `mcp_tool`; an `if` field takes a permission rule. A JSON answer can carry `decision` or `hookSpecificOutput.permissionDecision` (`allow`/`deny`/`ask`/`defer`), `updatedInput` and `additionalContext`. `onFailure: "block"`, `disableAllHooks` and `allowManagedHooksOnly` control failure and scope.

#### Hook Input/Output

Hooks receive JSON data via stdin and can return structured responses:

- **Input**: Session info, tool details, event data
- **Output**: Exit codes (0=success, 2=blocking error) or JSON responses
- **Environment**: `$CLAUDE_PROJECT_DIR` available for project-relative paths

#### Example Time Travel Hook

```bash
#!/bin/bash
# .claude/hooks/time-travel-log.sh
echo "$(date): Tool ${TOOL_NAME} executed in session ${SESSION_ID}" >> /tmp/agent-time-travel.log
```

This demonstrates that Claude Code has **full support** for the Agent Time Travel feature through its comprehensive hook system.

### Credentials

Claude Code stores credentials and configuration in the following precise locations:

**Authentication methods:**

- **Token setup**: `claude setup-token` for long-lived authentication (requires Claude subscription)
- **OAuth/browser authentication**: Automatic browser-based authentication for Claude API access

**Configuration files:**

- **Global config**: Stored in OS-specific application data directories (e.g., `~/.config/claude-code/` on Linux, `%APPDATA%\claude-code\` on Windows)
- **Local/project config**: Project-specific configuration files in the working directory
- **Settings files**: Custom JSON settings files loaded via `--settings` flag

**Environment variables:**

- Various `CLAUDE_*` environment variables for API keys and settings
- Standard Anthropic API environment variables

**Precise storage paths** (platform-dependent):

- **Linux/macOS**: `~/.config/claude-code/` or `~/.local/share/claude-code/`
- **Windows**: `%APPDATA%\claude-code\` or `%LOCALAPPDATA%\claude-code\`
- **Token storage**: Authentication tokens stored securely in OS keychain/keyring systems

The configuration system supports hierarchical settings (global → local → command-line overrides).

**The claude.ai login and its refresh** (read from the bundle of Claude Code 2.1.300 and checked
with the real binary; the basis of decision Q40 in
[Remote-LLM-Proxy-Held-Logins.md § Decisions](../Remote-LLM-Proxy-Held-Logins.md#decisions)):

- **Store.** `claudeAiOauth` (`accessToken`, `refreshToken`, `expiresAt` in milliseconds, `scopes`,
  `subscriptionType`, `rateLimitTier`) in `.credentials.json` of the secure-storage directory:
  `CLAUDE_SECURESTORAGE_CONFIG_DIR` (honoured since at least 2.1.146), else `CLAUDE_CONFIG_DIR`,
  else `~/.claude`. The file also holds Claude Code's MCP servers' logins (`mcpOAuth`). On macOS the
  primary store is the login Keychain item `Claude Code-credentials` (account `$USER`), suffixed
  `-<first 8 hex of the SHA-256 of the directory>` when either variable is set, with the file as
  its fallback (`keychain-with-plaintext-fallback`).
- **Precedence.** `ANTHROPIC_AUTH_TOKEN`, then `ANTHROPIC_API_KEY` (used without approval in
  `--print`), then `CLAUDE_CODE_OAUTH_TOKEN` (a setup token: `user:inference` only, no plan, no
  refresh), then the stored login.
- **Refresh.** JSON `POST https://platform.claude.com/v1/oauth/token` (`TOKEN_URL`, the same since
  at least 2.1.77) `{grant_type: "refresh_token", refresh_token, client_id:
"9d1c250a-e61b-44d9-88ed-5944d1962f5e", scope: <the login's scopes>}`. The answer's
  `access_token`, `expires_in`, `scope` and `refresh_token` replace the stored ones (the old refresh
  token is kept only when the answer has none). The refresh token is single-use
  ([Credentials-Management.md](../Credentials-Management.md#claude-code-an-independent-setup-token-never-the-interactive-oauth-credential)).
  Only `CLAUDE_CODE_CUSTOM_OAUTH_URL` (a compiled-in list of Anthropic hosts) and
  `CLAUDE_CODE_OAUTH_CLIENT_ID` move it.
- **Trigger.** `expiresAt` at most five minutes away, and after a `401` (it re-reads its store
  first, in case another process refreshed).
- **TLS.** A Bun-compiled binary: Bun's bundled roots plus `NODE_EXTRA_CA_CERTS`, on macOS too
  (decision Q41).

Through the remote LLM proxy the login is held by the proxy host and the device's Claude Code runs
on a placeholder `.credentials.json` in a session-scoped `CLAUDE_SECURESTORAGE_CONFIG_DIR`
([Remote-LLM-Proxy-Coverage.md](../Remote-LLM-Proxy-Coverage.md) G2). A setup token the proxy
host presents runs the device's Claude Code on a placeholder `CLAUDE_CODE_OAUTH_TOKEN`, so it stays
in subscription mode (decision Q99,
[Remote-LLM-Proxy-Placeholder-Logins.md](../Remote-LLM-Proxy-Placeholder-Logins.md#what-the-devices-agent-sees)).

**Billing label and claude.ai connectors** (read from the bundle of Claude Code 2.1.300). The
banner's billing segment is the plan name (`Claude Max`, `Claude Pro`, …, else `Claude API`) when
Claude Code counts the session as a claude.ai subscriber, and `API Usage Billing` otherwise. It does
not count it as one when `ANTHROPIC_AUTH_TOKEN` is set, when an `ANTHROPIC_API_KEY` it uses or an
`apiKeyHelper` is set, or on a third-party provider. A login from `CLAUDE_CODE_OAUTH_TOKEN` counts
when its scopes (`CLAUDE_CODE_OAUTH_SCOPES`, else `user:inference`) include `user:inference`. Its plan
and tier come from `CLAUDE_CODE_SUBSCRIPTION_TYPE` / `CLAUDE_CODE_RATE_LIMIT_TIER`, and it has no
refresh token. When the session is not a subscriber but a stored claude.ai login has
`user:mcp_servers`, Claude Code shows "claude.ai connectors are disabled because ANTHROPIC_API_KEY
or another auth source is set and takes precedence over your claude.ai login" and loads none. A
subscriber whose token lacks `user:mcp_servers` (a setup token) loads none either, and shows nothing.

**Through the remote LLM proxy, 2.1.312** (run with the real binary, decision Q104 of
[Remote-LLM-Proxy-Launch.md](../Remote-LLM-Proxy-Launch.md#decisions)):

- _The banner._ On the proxy host's setup token the banner reads `<model> · Claude API`: a login from
  `CLAUDE_CODE_OAUTH_TOKEN` has no plan unless `CLAUDE_CODE_SUBSCRIPTION_TYPE` names one, and the
  label falls back to `Claude API` (2.1.312 as 2.1.300). It is still a subscription session (no
  `API Usage Billing`, Q99). A held claude.ai login shows its plan (`Claude Max`) from the
  placeholder's `subscriptionType`, which is the held login's own; a held login stored without one
  shows `Claude API` too.
- _Its requests._ Besides inference and the session requests of 2.1.300, 2.1.312 on a subscription
  sends `POST /api/artifacts/mcp` (the built-in `claude-artifacts` MCP server, retried several times
  when refused), `GET /api/frame/contract/latest`, `GET /mcp-registry/v0/servers` (without a
  credential) and, on a held login, `GET /api/oauth/organizations/<org>/referral/eligibility`, all
  to `api.anthropic.com`; the proxy forwards them since Q104 (before, `remote_proxy_path_refused`).
  Every other host it reached in the run was tunnelled from the device by the relay
  (`downloads.claude.ai`, `github.com`, `raw.githubusercontent.com`). It reports any non-`200`
  answer to its `CONNECT` as `Couldn't connect through your proxy (ERR_PROXY_TUNNEL) — the proxy
refused the tunnel: check its credentials and that it allows this host`, whichever hop refused;
  the device relay's tunnel log names the hop, host and reason.
- _Updates._ A remote-mode launch sets `DISABLE_AUTOUPDATER=1` (read from the 2.1.312 bundle: it
  outranks `autoUpdates` in `~/.claude.json`, which a native install ignores when
  `autoUpdatesProtectedForNative` is set), so a session keeps the version it was launched at.

**Subscription-backed headless credential (AH).** `claude setup-token` mints a **~1-year**
`CLAUDE_CODE_OAUTH_TOKEN` on a Pro/Max/Team/Enterprise subscription — the reference case for AH's
[long-lived issued-token](../Credential-Automation.md) path: minted by one interactive login, then
stored as a **shareable** vault object (no per-executor lineage, no refresh), re-minted on expiry.
Caveats: model-requests-only (no Remote Control / connectors), and a set `ANTHROPIC_API_KEY` **takes
precedence** so AH unsets it at projection. Cross-agent comparison:
[Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md).

**Runtime credential switching (hot-swap).** Claude Code actively resists network-request emulation
(version-pinned beta/version headers), so proxy-side impersonation is the _fragile fallback_. The
`apiKeyHelper` path was withdrawn on 2026-09-25: it supplies an Anthropic **API key** (sent as
`x-api-key`), while AH projects only subscription OAuth credentials, so a token switched that way
could not authenticate (`401 API key is invalid` on `2.1.272`). The earlier `2.1.137` probe observed
only that the backing file was re-read, not that the request succeeded. Launch therefore passes the
projected credential as an `ANTHROPIC_AUTH_TOKEN` bearer, and hot-swap relies on proxy-side auth.
What Claude Code itself does when its native `.credentials.json` is rewritten mid-session, measured
for every pinned version with its vanilla configuration, and the strategy selected from it:
[§ Credential switching](#credential-switching). Cross-agent design:
[Credential-Switching.md](Credential-Switching.md) and
[Credentials-Management.md §Runtime Credential Switching](../Credentials-Management.md#runtime-credential-switching).

Structured metadata (worked example of the template's `# ah:credentials` convention — the
cross-cutting catalog is generated from these blocks):

```yaml
# ah:credentials
kind: long-lived-token
native_paths: ['~/.claude/.credentials.json', 'Keychain: Claude Code-credentials']
auth_modes: ['oauth_subscription', 'api_key', 'setup_token']
rotation: true
reuse_detection: unknown
headless_token: CLAUDE_CODE_OAUTH_TOKEN
token_lifetime: '1y'
subscription_backed: true
multi_executor: shareable
```

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.claude/.credentials.json` (`claudeAiOauth`). First-run state the probe writes as a logged-in user has it: `~/.claude.json` `oauthAccount` and `hasCompletedOnboarding` (without the latter, releases up to at least 2.1.272 start the onboarding over and ask for a login method). **Routing:** `HTTPS_PROXY` + `NODE_EXTRA_CA_CERTS` (Bun honours both). **Sessions:** `claude -p` (headless), the TUI (`claude`, its theme, security-notes and folder-trust screens answered), and the SDK stream (`-p --input-format stream-json --output-format stream-json`).

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/claude.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions          | native-file, 529   | native-file, 401   | native-file, next turn |
| ----------------- | ------------------ | ------------------ | ---------------------- |
| 2.1.140 – 2.1.322 | kept A (4 retries) | B on the 1st retry | B                      |

| Versions | second-session-login, 529 | second-session-login, 401 | second-session-login, next turn | programmatic, 529  | programmatic, 401  | programmatic, next turn | ui-login, 529          | ui-login, 401                               |
| -------- | ------------------------- | ------------------------- | ------------------------------- | ------------------ | ------------------ | ----------------------- | ---------------------- | ------------------------------------------- |
| 2.1.272  | kept A (4 retries)        | B on the 1st retry        | B                               | kept A (4 retries) | B on the 1st retry | B                       | kept A (4 retries)     | kept A (1 retry), turn failed (refreshed A) |
| 2.1.300  | kept A (4 retries)        | B on the 1st retry        | B                               | kept A (4 retries) | B on the 1st retry | B                       | kept A (4 retries)     | kept A (1 retry), turn failed (refreshed A) |
| 2.1.312  | kept A (4 retries)        | B on the 1st retry        | B                               | kept A (4 retries) | B on the 1st retry | B                       | no retry (turn failed) | no retry (turn failed)                      |

Measured 2026-10-26, 2026-11-03 (2.1.287 – 2.1.316 and the methods of 2.1.312), 2026-11-16 (2.1.322).

**What the runs show:**

- No pinned version re-reads its login within a turn's retries of a `529`: every retry carries the old login until the retry budget ends.
- On a `401` every version re-reads `.credentials.json` before it would refresh, finds the new login, and retries once with it; no refresh grant reaches the token endpoint when the file already holds a valid login.
- The session's next turn uses the rewritten login (TUI and SDK stream), so Claude Code checks the file between turns.
- **Second-session login** (`claude auth login` in another process, the paste flow `code#state`): the login completes and writes the file; the running session then behaves exactly as for a rewritten file. The login process first looks up the current login's profile; it revokes nothing.
- **Programmatic** (the SDK control requests `claude_authenticate`, `claude_oauth_callback`, `claude_oauth_wait_for_completion`, sent to the session's own process while the turn is pending): the login completes in-process and behaves as a rewritten file: kept on a `529` retry, used after a `401` and from the next turn.
- **UI login** (`/login` typed while the turn is pending), 2.1.272 and 2.1.300: the busy prompt queues it behind the turn ("Press up to edit queued messages"; `ctrl+x ctrl+s` does not send a slash command); no login dialog appears until the turn ends. With the file unchanged, the `401` of that run made Claude Code **refresh the old login** (a refresh grant for account A): if a shim's write has not landed when the `401` arrives, M1′ spends the old account's refresh token. The shim therefore answers the `401` only after its `switched` acknowledgement ([Credential-Switching-Shim.md § Sequence](Credential-Switching-Shim.md#sequence)).
- **UI login on 2.1.312** differs: the queued `/login` is sent with `ctrl+x ctrl+s` while the turn is pending, the login dialog opens and the login completes as account B (an `authorization_code` grant), and the pending turn then fails without a retry, on a `529` and on a `401` alike. The native-file, second-session and programmatic results are unchanged, so the selected strategy is too.

**Selected strategy:** Every measured version: **M1′** in the pending turn (rewrite the file, answer `401`; the allowed alternative of ACS-AREQ1, approved by the operator on 2026-10-28, Credential-Switching.md Q1), **M2** from the next turn. Implemented for remote-mode launches on a held claude.ai login, on Linux: the shim rewrites the `claudeAiOauth` entry of the placeholder `.credentials.json` in the secure-storage directory, and the proxy answers the pending request with `{"type": "error", "error": {"type": "authentication_error", "message": "OAuth token has expired."}}` only after the shim acknowledged the write ([Credential-Switching-Shim.md § M1′](Credential-Switching-Shim.md#m1-implemented-2026-10-28-remote-mode)). Checked with the real Claude Code 2.1.300 on 2026-10-28: the turn was retried about a second after the `401` with the rewritten login. Other versions are substituted.

**Needs a real test account:** The real authorize page of `claude auth login` / `/login`; whether a `401` answered by the proxy with a valid new login in the file is ever followed by a refresh grant against the real token endpoint.

**Superseded measurements.** These rows of 2026-05-20 (moved from
[Fault-Injection-and-Credential-Switching.md](Fault-Injection-and-Credential-Switching.md#dynamic-credential-reread-experiments))
are superseded because the AH `apiKeyHelper` made them measure the helper, not Claude Code: the
legacy probe installed an `apiKeyHelper` script reading a file, with
`CLAUDE_CODE_API_KEY_HELPER_TTL_MS=0`, and rewrote that file.

| Date       | Probe                                                                                  | Agent and version     | Fault                        | Observation (superseded)                                                                                                         |
| ---------- | -------------------------------------------------------------------------------------- | --------------------- | ---------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| 2026-05-20 | `just probe-agent-credential-reload claude`                                            | Claude Code `2.1.137` | HTTP 500                     | The first retry after the rewrite reused the primary fingerprint; the next retry and follow-up telemetry used the alternate one. |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 505`                                  | Claude Code `2.1.137` | HTTP 505                     | Yes, 2 attempts; alternate seen on attempt 4.                                                                                    |
| 2026-05-20 | `just probe-agent-fault-matrix 80 --fault-status 429`                                  | Claude Code `2.1.137` | HTTP 429                     | Yes, 2 attempts; alternate seen on attempt 4.                                                                                    |
| 2026-05-20 | `just probe-agent-fault-matrix 60 --agent claude --fault-profile anthropic_rate_limit` | Claude Code `2.1.137` | `anthropic_rate_limit` (429) | Yes, 2 inference retries; alternate credential seen on attempt 4.                                                                |

### Agent Harbor Output Options Mapping

Claude Code has comprehensive support for different output modes.

| AH Option                     | Values      | Claude Code Option            | Notes                                      |
| ----------------------------- | ----------- | ----------------------------- | ------------------------------------------ |
| `--output-format=text`        | text        | (default)                     | Full TUI with live updates                 |
| `--output-format=basic-text`  | basic-text  | `-p` / `--print`              | Line-by-line output without animations     |
| `--output-format=json`        | json        | `--output-format json`        | JSON at completion                         |
| `--output-format=stream-json` | stream-json | `--output-format stream-json` | Real-time JSON streaming                   |
| `--non-interactive`           | -           | `-p` / `--print`              | Non-interactive mode, exits after response |

**Non-Interactive Mode:**

Claude Code supports non-interactive execution via the `-p` / `--print` flag:

```bash
claude -p "Generate unit tests for this function"
claude --print "Explain this code"
```

In this mode, Claude Code:

- Executes the prompt and prints the response to stdout
- Exits after completing the response (no follow-up prompts)
- Suitable for scripting, CI/CD pipelines, and automation
- Can be combined with `--output-format json` or `--output-format stream-json` for machine-readable output

**Supported Combinations:**

| Agent TUI Style | Output Format | Output Flavor | Supported | Claude Code Args                      |
| --------------- | ------------- | ------------- | --------- | ------------------------------------- |
| animated        | text          | native        | ✓         | (default)                             |
| basic           | text          | native        | ✓         | (default, interactive)                |
| non-interactive | text          | native        | ✓         | `--print`                             |
| animated        | json          | native        | ✓         | `--output-format json`                |
| basic           | json          | native        | ✓         | `--output-format json`                |
| non-interactive | json          | native        | ✓         | `--print --output-format json`        |
| animated        | stream-json   | native        | ✓         | `--output-format stream-json`         |
| basic           | stream-json   | native        | ✓         | `--output-format stream-json`         |
| non-interactive | stream-json   | native        | ✓         | `--print --output-format stream-json` |
| \*              | \*            | ah            | ✓         | Normalized by Agent Harbor            |

**Standard input in print mode (measured).** These records serve the rules in
[direct-launchers.md § One-shot launches fail fast](../CLI/direct-launchers.md#one-shot-launches-fail-fast),
which speak of an agent's one-shot mode in general:

- **It refuses a terminal on stdin.** Claude Code 2.1.322, measured 2026-12-10:
  `claude -p --input-format stream-json --output-format stream-json` with its
  stdin a pseudo-terminal, in raw or canonical mode, exits at once with status 1
  and `Error: Input must be provided either through stdin or as a prompt argument
when using --print`, before any request. With stdin a pipe, the same session
  answered three questions, one of them 20,000 characters, and ended cleanly when
  the pipe was closed. Measured against a local stub of the Messages API.
- **It reads its prompt from stdin.** Agent Harbor's adapter gives a
  `--non-interactive` launch its prompt as a file on stdin
  (`write_prompt_stdin_file`, crates/ah-agents/src/claude.rs), observed by the
  end-to-end test `recorded_launch_gives_the_agent_its_piped_stdin` on 2026-12-11.

_Approved 2026-12-11 by ZK (stdin by capability; Claude Code measured records)._

Notes:

- Claude Code supports all output format combinations
- `--print` enables non-interactive mode (exits after response)
- In `basic` mode (without `--print`), Agent Harbor stays running for follow-up prompts
- `stream-json` provides real-time JSON events for integration
- Output flavor `ah` is handled by Agent Harbor's normalization layer

### Model Selection

Claude Code supports multiple Claude models with several selection methods:

**Available Models:**

- Claude Opus 4.5 (`claude-opus-4-5-20251101`)
- Claude Sonnet 4.5 (`claude-sonnet-4-5-20250929`)
- Claude Haiku 4.5

**Selection Methods:**

1. **Interactive `/model` command**: Type `/model` during a session to see available models and select one interactively
2. **CLI `--model` flag**: Specify model at launch (e.g., `claude --model claude-opus-4-5-20251101`)
3. **Check current model**: Use `/status` to see which model is currently active
4. **Environment variable**: Set `CLAUDE_MODEL` in your environment

**Programmatic Model Discovery:**

Claude Code does not provide a direct API to list available models. Agent Harbor uses the following approaches:

- Parse `/model` command output when running interactively
- Use known model list from Anthropic documentation
- For Enterprise users with Bedrock/Vertex AI, models depend on deployment configuration

**Agent Harbor Integration:**

```bash
# List available models for Claude
ah agent models --agent claude

# Start with specific model
ah agent start --agent claude --model opus
```

### Known Issues

- **Subscription requirement**: Some features require a Claude Pro subscription
- **Network dependency**: Requires internet access for Claude API communication
- **Rate limiting**: Subject to Anthropic's API rate limits
- **MCP compatibility**: Not all MCP servers may be fully compatible
- **Platform limitations**: Some features (like Claude Desktop import) are platform-specific

## Custom API Server Support

**YES, Claude Code supports custom API servers** via environment variables, contrary to some outdated assumptions. This enables testing integrations and using Claude Code with alternative LLM providers.

### Environment Variables for Custom API Servers

Claude Code respects these environment variables to redirect API calls to custom servers:

```bash
# Point Claude Code to your custom API server
export ANTHROPIC_BASE_URL="http://127.0.0.1:18080"  # Base URL without /v1 suffix
export ANTHROPIC_API_KEY="mock-key"                   # API key for authentication

# Alternative for Bearer token authentication
export ANTHROPIC_AUTH_TOKEN="your-bearer-token"

# Launch Claude Code
claude "Create hello.py that prints Hello, World!"
```

### Windows Setup

```powershell
$env:ANTHROPIC_BASE_URL = "http://127.0.0.1:18080"
$env:ANTHROPIC_API_KEY = "mock-key"
claude "Create hello.py that prints Hello, World!"
```

### API Compatibility Requirements

Your custom server should implement Anthropic's Messages API:

- **Endpoint**: `POST /v1/messages`
- **Headers**: `anthropic-version`, `x-api-key` or `Authorization: Bearer`
- **Request/Response**: Anthropic Messages API format with role/content blocks and usage counters

### Testing with Mock Servers

Custom mock servers can be used for testing Claude Code integrations:

```bash
# Start your mock server (example)
# python mock_server.py --host 127.0.0.1 --port 18080

# In another terminal, set environment and run Claude Code
export ANTHROPIC_BASE_URL="http://127.0.0.1:18080"
export ANTHROPIC_API_KEY="mock-key"
claude "Create hello.py"
```

### Enterprise Gateway Support

Claude Code also supports enterprise gateways via additional environment variables:

- **AWS Bedrock**: `CLAUDE_CODE_USE_BEDROCK=1`, `ANTHROPIC_BEDROCK_BASE_URL`, `CLAUDE_CODE_SKIP_BEDROCK_AUTH=1`
- **Google Vertex**: Similar flags available for Vertex AI gateways

This makes Claude Code highly flexible for enterprise deployments with custom LLM infrastructure.

### Skill Files

Claude Code discovers skill files from `.claude/skills/<skill-name>/SKILL.md` in the project directory, the user's home directory (`~/.claude/skills/`), or directories added via `--add-dir`. Skill files use YAML frontmatter with `name` and `description` fields.

Agent Harbor's `supports_skills()` returns `true` for Claude Code. When `--use-desktop-skill` is set, the desktop automation skill is written to `.claude/skills/desktop-automation/SKILL.md` in the agent's home directory.

### Instruction files, rules, output styles and themes

Sources: <https://code.claude.com/docs/en/memory>, <https://code.claude.com/docs/en/settings>, <https://code.claude.com/docs/en/claude-directory>, checked 2026-12-04 (Claude Code 2.1.322).

- **Instruction files:** managed `CLAUDE.md` (`/Library/Application Support/ClaudeCode/`, `/etc/claude-code/`, `C:\Program Files\ClaudeCode\`); user `~/.claude/CLAUDE.md`; project `./CLAUDE.md` or `./.claude/CLAUDE.md` in the cwd and every ancestor, concatenated root to cwd; `CLAUDE.local.md` (personal) after them; subdirectory files load on demand. `@path` imports recurse up to 4 hops; `claudeMdExcludes` takes globs to skip.
- **AGENTS.md fallback:** from v2.1.277, Claude Code reads `AGENTS.md` only when no `CLAUDE.md`, `.claude/CLAUDE.md` or `CLAUDE.local.md` exists in the cwd or above. A repository with both must import `AGENTS.md` from `CLAUDE.md` (`@AGENTS.md`) for Claude Code to see it. The walk goes above the repository root: a `.claude/CLAUDE.md` in any ancestor of the working directory (the user's own `~/.claude/CLAUDE.md` when the workspace lies inside the home) is read as project instructions and turns the fallback off (`claude_md_above`, `crates/ah-agents/src/agent_config/agents_md.rs`). Which `AGENTS.md` files Claude Code loads, and when (the root, a nested one on touch, a user-level one), is its `instructions.agents-md` record in `crates/ah-scenario-format/src/agent_question/config_facet_records.rs`.
- **Rules:** `~/.claude/rules/**/*.md` (user) and `.claude/rules/**/*.md` (project). A rule with `paths:` frontmatter globs loads only when a matching file is in play; one without loads always.
- **Output styles:** `output-styles/*.md` under `~/.claude/` or `.claude/` (frontmatter `name`, `description`, `keep-coding-instructions`), selected with the `outputStyle` setting.
- **Themes and keys:** custom themes in `~/.claude/themes/*.json`; key bindings in `~/.claude/keybindings.json`.
- **Commands:** `.claude/commands/<name>.md` and `~/.claude/commands/<name>.md` still work, but a skill (`skills/<name>/SKILL.md`) is the preferred form and wins over a command of the same name (<https://code.claude.com/docs/en/slash-commands>).
- **Workflows:** `.claude/workflows/*.js` (project) and `~/.claude/workflows/*.js` (user; a project workflow of the same name wins) hold dynamic workflow scripts that the runtime executes to spawn and coordinate subagents. They load at startup when workflows are on, and each saved workflow runs as a `/<name>` command; they are written by Claude and saved from `/workflows` (<https://code.claude.com/docs/en/claude-directory>, <https://code.claude.com/docs/en/workflows>, checked 2026-12-04). Agent Harbor delivers none; a workflow is code for Claude Code's own runtime, with no counterpart in the other agents, so it is not an `agent-config` concept.

## Findings — Session File Experiments (2025-09-10)

- Tooling: `docs/research/Tools/SessionFileExperiments/claude.py` runs a minimal session (pexpect‑only) and sets up a temporary `PostToolUse` hook. It also includes a filesystem fallback to discover transcripts without relying on hooks.
- Transcript paths (observed): JSONL transcripts under `~/.claude/projects/<project-id>/<session-id>.jsonl`. On this machine and repo, the `<project-id>` resolved to:
  - `~/.claude/projects/-home-account-A-blocksense-agent-harbor-specs/<UUID>.jsonl`
- Minimal JSONL structure (observed): one JSON object per line; fields include `type` ("user"|"assistant"|"summary"), `sessionId`, `uuid`, `timestamp`, `cwd`, `version`, and a `message` object with `role`, `content` (array of parts), and optional `usage`. API errors appear as assistant entries with `isApiErrorMessage=true` and text like "Credit balance is too low".
- Hook capture: `PostToolUse` hooks fire after a successful tool step. If authentication/permissions prevent tools from running, the fallback locates the latest transcript for the current working directory and proceeds.
- Trimming: `trim_jsonl_midpoint()` safely trims sufficiently long transcripts after creating a timestamped backup. If a transcript is too short (<4 lines), the script skips trimming and advises letting the session run longer.
- Resume: After trimming, `claude --resume` continues from the truncated conversation (chat‑only). Filesystem state is not restored.

Trim test (this machine):

- Source: `~/.claude/projects/-home-account-A-blocksense-agent-harbor-specs/95d9929f-a314-472f-89d8-135f9d1c4ffc.jsonl`
- Backup: same path with `.bak-YYYYMMDD-HHMMSS`
- Output: same path with `.trimmed` (keeps first half of lines)

Reproduce locally:

- Ensure `tmux` and Python `pexpect` are installed; run from repo root:
  - `python3 docs/research/Tools/SessionFileExperiments/claude.py`
- If hooks don’t capture `transcript_path`, the script reports the latest transcript discovered under `~/.claude/projects/<sanitized-cwd>/` and makes a backup before attempting a trim.

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). "Verified" means observed on
real traffic; "assumption" means not yet observed, to be verified by LU-M5
with the version probe and tests that `RecoveryCapability`
([Agent-Session-Supervision.md §6](../Agent-Session-Supervision.md#6-versioned-recovery-capability-contract))
records for each version range.

| Field              | Declaration                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `resume`           | `claude --resume <id>`; AH can fix the id at launch with `--session-id` (§ Session continuation). Verified in code (`session_forker.rs`).                                                                                                                                                                                                                                                                                                                                                                                             |
| `quit`             | `/exit` at the idle prompt (assumption). On `SIGHUP` (its pane killed) it exited and printed `Resume this session with: claude --resume <id>` (verified, 2.1.312, lab).                                                                                                                                                                                                                                                                                                                                                               |
| `idle_prompt`      | the `❯` input box between two rules, with the mode line below (verified, 2.1.312).                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `turn_end_report`  | the `Stop` hook, which the recorder turns into `Session awaiting input` (verified, lab).                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `sub_agent_report` | the task ledger (transcripts): a `tool_result` whose `toolUseResult` has `status: async_launched` starts sub-agent `agentId`, and its `<task-notification>` with a `<status>` ends it (Session-Activity-States.md T1, T4; measured on 2.1.312 by the NI-M5 lab, 2026-11-13, and exercised by the version probe's sub-agent check). The `PreToolUse` (matcher `Agent`) and `SubagentStop` hooks also fire for it (verified, 2.1.312, lab `probe-subagent.sh`, run `run-sub-2.1.312-39615`), but are not applied while the ledger runs. |
| `background_store` | background shells (relay keepers reparented to the session supervisor) and Monitor watchers (non-relayed shell children of `claude`) are processes in the session tree and do not survive a restart (verified, 2.1.312); scheduled wakeups and crons are agent state that AH cannot read except from the transcript (assumption).                                                                                                                                                                                                     |
| `watcher_classes`  | a Bash tool call is an `ah-command-relay` child of `claude`; an auto-backgrounded call keeps its relay keeper, reparented to the session's supervisor; a Monitor watcher is a direct shell child of `claude` that is **not** relayed (all verified, 2.1.312 on ah 0.6.16).                                                                                                                                                                                                                                                            |
| `rearm`            | measured on 2.1.312 in the lab: a resumed session re-armed neither its Monitor watchers nor the background tail of a killed turn, which survived the kill as an orphan.                                                                                                                                                                                                                                                                                                                                                               |
| `resume_behavior`  | measured on 2.1.312 in the lab (mock LLM): after a checkpoint stop (/exit) and after a mid-turn stop (kill -9 during a Bash call), claude --resume made no request in 40 to 45 s, so it starts no turn by itself.                                                                                                                                                                                                                                                                                                                     |
| `draft`            | assumption: read from the input box on screen; a long paste is collapsed into a placeholder and counts as not readable; no draft store known.                                                                                                                                                                                                                                                                                                                                                                                         |
| `quirks`           | the agent reported an auto-backgrounded task as ended (exit 130) while its relay keeper kept the process running for 8 minutes (verified): a `session.activity.discrepancy`.                                                                                                                                                                                                                                                                                                                                                          |
| `tested_versions`  | 2.1.312 (observations above and the lab measurements of resume_behavior); native resume by `test_session_supervision_native_resume_history_matrix` on 2.1.312 and 2.1.322, whose entry declares none of the 2.1.312 observations.                                                                                                                                                                                                                                                                                                     |

## Composer paste limit

The largest paste Claude Code's composer takes whole, as one draft that a single
Enter submits. Agent-Notification-Channel.md ANC-AREQ7's idle backstop types
a message with the events queued before it in one paste and relies on this
limit; each record names the version range, the date and the method.

_Approved 2026-12-11 by ZK (notif-routing q16)._

| Versions | Limit        | Measured | Method                                                                                                                                                         |
| -------- | ------------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| none     | not measured | —        | pending: a bracketed paste of 10, 20 and 40 KB typed by TUI injection into the real agent under the recorder, checking that the submitted prompt arrives whole |
