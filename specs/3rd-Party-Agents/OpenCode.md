# OpenCode — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

OpenCode is an open-source AI coding assistant CLI tool with TUI and headless server capabilities, supporting multiple AI providers and custom agents.

- **Website**: <https://opencode.dev/>
- **Documentation**: <https://docs.opencode.dev/>
- **GitHub**: <https://github.com/opencode-ai/opencode>
- **Version**: 0.6.3 (as of this writing)

### Task start-up command

OpenCode can be started with a specific task prompt in several ways:

1. **Interactive TUI with prompt**:

   ```bash
   opencode --prompt "Implement a user authentication system"
   ```

2. **Run command with message**:

   ```bash
   opencode run "Generate unit tests for this function"
   ```

3. **Continue last session**:

   ```bash
   opencode --continue
   ```

4. **Continue specific session**:

   ```bash
   opencode --session <session-id>
   ```

5. **With specific model**:

   ```bash
   opencode --model openai/gpt-4 "Refactor this legacy code"
   ```

6. **With custom agent**:
   ```bash
   opencode --agent my-custom-agent "Implement feature X"
   ```

### Checkpointing (point-in-time restore of chat + filesystem)

No official checkpointing mechanism is documented for OpenCode that restores both chat and filesystem state to a specific moment in time.

- Scope: No file‑system snapshotting documented.
- Restore: N/A. Use external VCS or custom workflows if rollback is required.

### Session continuation (conversation resume)

OpenCode materials reference sessions and exports, which concern conversation state rather than workspace snapshots.

- **Session continuation**: `--continue` resumes the last session
- **Session ID resumption**: `--session <id>` resumes a specific session by ID
- **Session export**: `opencode export [sessionID]` exports session data as JSON
- **Session sharing**: `--share` for sharing sessions
- **Automatic session tracking**: Sessions are automatically saved with unique IDs

### Where are chat sessions stored?

- Export format: JSON via `opencode export`
- Persistence: Sessions persist across restarts; storage directory is platform‑specific under the app’s config data directory

### What is the format of the persistent chat sessions?

- Exported JSON structure; trimming to a specific point is not documented. Prefer built‑in export and resume semantics.

### How is the use of MCP servers configured?

OpenCode does not appear to have built-in MCP (Model Context Protocol) server support based on available help documentation:

**Command-line options:**

- No MCP-related command-line options documented

**MCP management commands:**

- No MCP management commands available

**Configuration files:**

- No MCP configuration files documented

**Environment variables:**

- No MCP-related environment variables documented

Note: OpenCode may support MCP indirectly through provider integrations, but no direct MCP server configuration is documented.

### Support for custom hooks

For Agent Time Travel feature (commands executed after every agent step), OpenCode does not appear to have built-in support for custom step-level hooks. However, it does provide customization through:

1. **Custom Agents**:
   - **Agent creation**: `opencode agent create` to create new custom agents
   - **Agent selection**: `--agent` flag to specify which agent to use
   - **Agent configuration**: Agents can be customized with different behaviors and capabilities

2. **Provider Integration**:
   - **Multi-provider support**: Supports various AI providers through the model system
   - **GitHub integration**: `opencode github` command for GitHub-specific agent management
   - **Model selection**: `-m, --model` to specify provider/model combinations

3. **Server Mode**:
   - **Headless server**: `opencode serve` starts a headless server
   - **Network configuration**: `--port` and `--hostname` for server configuration
   - **API access**: Server mode enables programmatic access to OpenCode functionality

Note: While custom agents and server mode provide extensibility, there is no documented support for automatic execution of custom commands after every agent step as required for the Agent Time Travel feature.

### Credentials

OpenCode uses a provider-based authentication system with the following precise storage locations:

**Authentication methods:**

- **Provider login**: `opencode auth login [url]` to authenticate with providers
- **Logout**: `opencode auth logout` to remove credentials
- **List providers**: `opencode auth list` to see configured providers

**Configuration files:**

- **Main config directory**: Stored in OS-specific application data directories
- **Provider-specific configs**: Individual provider authentication stored within main config
- **Local configuration**: Project-specific or user-specific configuration files

**Environment variables:**

- Provider-specific environment variables for API keys (varies by provider)
- Standard API key environment variables for supported providers

**Precise storage paths** (platform-dependent):

- **Linux/macOS**: `~/.config/opencode/` or `~/.local/share/opencode/`
- **Windows**: `%APPDATA%\opencode\` or `%LOCALAPPDATA%\opencode\`
- **Secure storage**: Authentication tokens stored in OS keychain/keyring systems when available

**Provider-specific storage:**

- Different AI providers may use different credential storage mechanisms
- Some providers may use API keys, OAuth tokens, or other authentication methods

### Agent Harbor Output Options Mapping

OpenCode has partial support for different output modes.

| AH Option                     | Values      | OpenCode Option             | Notes                               |
| ----------------------------- | ----------- | --------------------------- | ----------------------------------- |
| `--output-format=text`        | text        | (default)                   | Full TUI with live updates          |
| `--output-format=basic-text`  | basic-text  | `-q` / `--quiet`            | Disables spinner, quiet mode        |
| `--output-format=json`        | json        | `-f json`                   | JSON output in non-interactive mode |
| `--output-format=stream-json` | stream-json | Not documented              | Feature requested in issues         |
| `--non-interactive`           | -           | (inherent in non-TUI modes) | Non-interactive execution           |

**Supported Combinations:**

| Output Format     | Output Flavor | Non-Interactive | Supported | OpenCode Args    | Fallback |
| ----------------- | ------------- | --------------- | --------- | ---------------- | -------- |
| text              | native        | no              | ✓         | (default)        | -        |
| basic-text        | native        | no              | ✓         | `-q`             | -        |
| json              | native        | yes             | ✓         | `-f json`        | -        |
| basic-text + json | native        | yes             | ✓         | `-q -f json`     | -        |
| stream-json       | native        | yes             | ✗         | -                | json     |
| basic             | stream-json   | native          | ✗         | -                | json     |
| \*                | \*            | ah              | ✓         | Normalized by AH | -        |

Notes:

- OpenCode uses `-f json` for JSON output (not `--output-format`)
- `-q` / `--quiet` disables spinner animation for scripting
- Stream-JSON support has been requested but not yet documented
- JSON Lines parsing available through opencode-mcp integration
- Output flavor `ah` is handled by Agent Harbor's normalization layer
- Use `--strict-output-spec` to fail instead of falling back

### Known Issues

- **Early development**: As a newer tool (v0.6.3), some features may be in active development
- **Provider compatibility**: Feature availability may vary across different AI providers
- **Network dependency**: Requires internet access for AI provider communication
- **TUI limitations**: Terminal user interface may have limitations on some systems
- **Agent customization**: Custom agent creation and management features are still evolving
- **No stream-json**: Streaming JSON output not yet documented

## Findings — Session File Experiments (2025-09-10)

- Tooling: `docs/research/Tools/SessionFileExperiments/opencode.py` runs a minimal interactive session (pexpect‑only).
- Storage (observed): No sessions persisted yet on this machine; `opencode export` reports "No sessions found". Logs present under `~/.local/share/opencode/log/` with per‑run logs like `2025-09-09T233616.log`.
- Export: Use `opencode export [sessionID]` to export session JSON when sessions exist. Back up and trim mid‑array with `trim_json_array_midpoint()` when experimenting.

How to produce session files (recommended procedure):

- Start: `opencode --prompt "Create a file 'experiment.tmp' with one line, then print it."`
- Follow-up: "Append a second line and show the file again."
- After activity, run: `opencode export` (or `opencode export <sessionID>`) to write JSON to stdout; save it to a file.
- Then back up and trim mid‑array using `trim_json_array_midpoint()`.

## ACP Mode for Integration Testing

OpenCode supports the Agent Client Protocol (ACP) for programmatic agent-client communication.
This is the recommended mode for automated integration testing with the LLM API Proxy.

### Launching OpenCode in ACP Mode

```bash
# Basic ACP mode (uses stdin/stdout for JSON-RPC 2.0)
opencode acp

# With specific working directory
opencode acp --cwd /path/to/project

# With network options (for remote connections)
opencode acp --port 8000 --hostname 127.0.0.1
```

**Source Reference**: `vendor/opencode/packages/opencode/src/cli/cmd/acp.ts`

### ACP Protocol Details

OpenCode implements the Agent Client Protocol with JSON-RPC 2.0 over stdin/stdout:

| ACP Method        | Support | Description                                                 |
| ----------------- | ------- | ----------------------------------------------------------- |
| `initialize`      | ✓       | Protocol negotiation with capability exchange               |
| `session/new`     | ✓       | Create new session, returns session_id and available models |
| `session/load`    | ✓       | Load existing session with history replay                   |
| `session/prompt`  | ✓       | Send user message, receive streaming response               |
| `session/cancel`  | ✓       | Abort current operation                                     |
| `setSessionModel` | ✓       | Change model for session                                    |
| `setSessionMode`  | ✓       | Switch operational mode (ask, code, architect)              |

**SessionUpdate Events**: OpenCode streams updates via `sessionUpdate` notifications:

- `agent_message_chunk` - Assistant response text chunks
- `agent_thought_chunk` - Thinking/reasoning blocks
- `tool_call` - Tool invocation with status (Pending → InProgress → Completed/Failed)
- `tool_call_update` - Tool execution progress and results
- `plan` - Todo list / plan entries

**Source Reference**: `vendor/opencode/packages/opencode/src/acp/agent.ts`

### Turn Completion Over ACP

ACP ends a prompt turn with the `session/prompt` response, sent after the
turn's `session/update` notifications
([Prompt Turn](https://agentclientprotocol.com/protocol/prompt-turn)), so a
client reads a reply as the `agent_message_chunk` updates that precede the
response. opencode releases before **1.18.14** break that order, including
1.14.31, the version the Agent Harbor dev shell pins:

- The adapter relays text deltas from a background loop over its own HTTP
  server's event stream, and fetches the whole message over HTTP before
  forwarding each delta. `prompt` answers as soon as its HTTP prompt call
  returns and does not wait for that loop, so the last deltas of a reply can
  reach the client **after** the response (`packages/opencode/src/acp/agent.ts`
  at `v1.14.31`: `runEventSubscription`, the `message.part.delta` case of
  `handleEvent`, and `prompt`; `src/acp/service.ts` and `src/acp/event.ts`
  from the 1.17 line). In a traced run of `e2e_agent_fork_acp_capability_probe`
  the reply `FORK-ANSWER-oc` arrived as `F` and `OR` before the response and
  `K` after it.
- Nothing in those releases marks the end of a reply. The loop forwards only
  model-driven events (text and reasoning deltas, tool parts, permission
  requests); the `usage_update` is sent by `prompt` itself; and the history
  replays of `session/load` and `session/fork` are sent by their request
  handlers. No message, and nothing a client can send, is ordered after the
  last delta.
- 1.18.14 fixed it: `prompt` runs inside `runUntilIdle` (`src/acp/event.ts`)
  and answers only once the same loop has handled the session's
  `session.status` idle event, which is queued after the turn's deltas.

**Agent Harbor's mitigation.** The agent-fork ACP host
(`crates/ah-agents/src/agent_fork/acp_host.rs`) identifies opencode by
`agentInfo.name` `OpenCode` from `initialize`. For a release before 1.18.14,
or a version that is not a plain `MAJOR.MINOR.PATCH` release (a source build
reports `local`), it keeps collecting the session's updates after the
`session/prompt` response until the session has sent nothing for one second,
bounded by the request timeout. opencode 1.18.14 and later, and every other
agent, get the exact ACP rule with no added latency.

**Limit.** The quiet window is a heuristic, not a guarantee. The largest gap
measured between two deltas of one reply across fifteen runs of
`e2e_agent_fork_acp_capability_probe` was 86 ms, so one second leaves an
order of magnitude of headroom. But if the host stalls the adapter's relay for
longer than a second after the response (for example, a heavily overloaded
machine), the reply is cut short, and the late deltas are then read as the
start of the session's next turn, if one follows soon enough. Each opencode
turn also costs one extra second. Neither limit applies from 1.18.14, so
moving the dev-shell pin to 1.18.14 or later removes the mitigation from use
entirely.

Two deterministic workarounds exist for the affected releases, and Agent
Harbor uses neither. Forking the session again after each turn and reading
the fork's history replay would persist an extra opencode session per turn in
the user's session store, which opencode cannot close over ACP. Reading the
reply from opencode's HTTP API (`opencode acp --port`) would couple the
generic ACP host to a second, opencode-specific interface.

### Configuring OpenCode to Use LLM API Proxy

OpenCode's provider system allows pointing to a custom LLM endpoint. Create an `opencode.jsonc`
file in the project directory:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "test-proxy": {
      "name": "LLM API Proxy",
      "npm": "@ai-sdk/openai-compatible",
      "options": {
        "baseURL": "http://localhost:18081/v1",
        "apiKey": "test-session-key",
      },
      "models": {
        "test-model": {
          "name": "Test Model",
          "id": "gpt-4",
          "tool_call": true,
          "limit": {
            "context": 128000,
            "output": 4096,
          },
        },
      },
    },
  },
  "model": "test-proxy/test-model",
  "disabled_providers": ["anthropic", "openai", "google"],
}
```

**Key Configuration Points**:

1. **baseURL**: Must include `/v1` path (e.g., `http://localhost:18081/v1`)
2. **apiKey**: Used for session isolation in the proxy (can be dummy for testing)
3. **npm**: Use `@ai-sdk/openai-compatible` for OpenAI-style API or `@ai-sdk/anthropic` for Anthropic
4. **disabled_providers**: Prevents OpenCode from using real LLM providers
5. **model**: Format is `{provider-id}/{model-id}` (e.g., `test-proxy/test-model`)

**Source References**:

- Provider configuration: `vendor/opencode/packages/opencode/src/provider/provider.ts`
- Config loading: `vendor/opencode/packages/opencode/src/config/config.ts`

### Configuration Precedence

OpenCode loads configuration in this order (later overrides earlier):

1. Remote well-known configs (lowest priority)
2. Global user config (`~/.opencode/opencode.jsonc`)
3. Custom config via `--config` flag
4. Project config (`./opencode.jsonc` in working directory)
5. Inline config via `OPENCODE_CONFIG_CONTENT` env var (highest priority)

### Using Anthropic API Style

For testing with Anthropic API format:

```jsonc
{
  "provider": {
    "test-proxy-anthropic": {
      "name": "LLM API Proxy (Anthropic)",
      "npm": "@ai-sdk/anthropic",
      "options": {
        "baseURL": "http://localhost:18081",
        "apiKey": "test-session-key",
      },
      "models": {
        "claude": {
          "id": "claude-3-5-sonnet-20241022",
          "tool_call": true,
          "limit": { "context": 200000, "output": 8192 },
        },
      },
    },
  },
  "model": "test-proxy-anthropic/claude",
}
```

**Note**: Anthropic baseURL does NOT include `/v1` (endpoint is `/v1/messages`).

### Local OpenCode Build

A local build of OpenCode is available in the nix dev shell as `opencode-local`, built from
the git submodule at `vendor/opencode`. This allows:

- Pinning to a specific version for reproducible testing
- Adding debugging hooks or test-specific patches
- Fixing ACP protocol mismatches without waiting for upstream

```bash
# Use local build
opencode-local acp

# Modify source and rebuild
cd vendor/opencode
vim packages/opencode/src/acp/agent.ts
git add -A && git commit --no-gpg-sign -m "fix: ACP compatibility"
cd ../..
nix flake update opencode-local
```
