# Grok Build CLI — Integration Notes

> Research completed for M0 (2026-06-29). Sections marked **requires M1 verification** need empirical PoC runs against the LLM API Proxy.

## Overview

Grok Build CLI (`grok`) is xAI's terminal coding agent with an interactive TUI, headless single-turn mode, and Agent Client Protocol (ACP) over stdio. It is **distinct** from the browser Grok chat adapter in Agent Harbor's Electron app (`--service grok` / ask-expert).

- **Website**: <https://x.ai/>
- **Documentation**: Bundled user guide at `~/.grok/docs/user-guide/` (installed with binary); `~/.grok/README.md`
- **Source/GitHub**: **Closed-source** — no public source repository. Binary distributed via nixpkgs (`grok` package) and xAI installers. No `vendor/grok` submodule in Agent Harbor.
- **Version tested**: `grok 0.2.73 (9ff14c43bb)` (2026-06-29)
- **Short description**: Rust-native CLI coding agent with TUI, headless JSON output, session persistence, MCP, hooks, rewind/checkpoint semantics, and ACP stdio for programmatic control.

### Vendor / packaging status

| Item                    | Status                                                                                       |
| ----------------------- | -------------------------------------------------------------------------------------------- |
| `vendor/grok` submodule | **Not present** — closed-source CLI-only research path                                       |
| Nix package             | Available as `grok-0.2.73` in nixpkgs (symlinked in dev shell via `~/.nix-profile/bin/grok`) |
| Binary type             | Rust ELF native binary (not Node.js)                                                         |
| Bundled assets          | `~/.grok/docs/`, `~/.grok/bundled/skills/`, `~/.grok/vendor/rg-*` (ripgrep)                  |

---

## Integration Path Decision: ACP-First

**Decision:** Primary Agent Harbor integration uses **ACP via `grok agent stdio`**.

**Rationale:**

1. **Structured protocol** — `updates.jsonl` and ACP `session/update` notifications provide machine-readable tool-call lifecycle events without ANSI/TUI parsing.
2. **Matrix parity** — Matches tier-2 reference agents (OpenCode `acp`, Goose `acp`) in `acp-client-runs-scenario` test infrastructure.
3. **Proxy routing** — `grok agent` subcommand exposes `--cli-chat-proxy-base-url` and `--xai-api-base-url` for LLM API Proxy redirection without disturbing OAuth to `auth.x.ai`.
4. **Recording contract** — ACP handshake + `session/prompt` maps cleanly to scenario-driven E2E tests.
5. **Secondary path** — Native TUI mode (`grok` default) remains supported via session file watcher (`chat_history.jsonl`) and output matcher for harness parity; ACP is preferred for automated matrices.

**ACP launch:**

```bash
grok agent stdio
# With proxy override (also available on `grok agent` parent command):
grok agent --cli-chat-proxy-base-url http://127.0.0.1:18081/v1 stdio
```

**AH mapping:** `acp_binary_name()` → `"grok"`, `acp_args()` → `["agent", "stdio"]`.

---

### Task start-up commands

Grok supports interactive TUI, headless single-turn, and ACP agent modes.

**Interactive / non-interactive control:**

| Mode                        | Invocation                                                  | Notes                               |
| --------------------------- | ----------------------------------------------------------- | ----------------------------------- |
| Interactive TUI (default)   | `grok [PROMPT]`                                             | Full alternate-screen TUI           |
| Inline TUI (less animation) | `grok --no-alt-screen [PROMPT]`                             | Runs inline instead of alt-screen   |
| Headless single-turn        | `grok -p "prompt"` or `grok --single "prompt"`              | Prints response to stdout and exits |
| ACP (programmatic)          | `grok agent stdio`                                          | JSON-RPC over stdin/stdout          |
| Auto-approve tools          | `--always-approve` or `--permission-mode bypassPermissions` | Skips permission prompts            |

**Output format control (headless):**

| Format             | Flag                             | Values                           |
| ------------------ | -------------------------------- | -------------------------------- |
| Plain text         | `--output-format plain`          | Default for headless             |
| JSON at completion | `--output-format json`           | Implied when `--json-schema` set |
| Streaming JSON     | `--output-format streaming-json` | Real-time JSON events            |

**Session resume:**

| Action                         | Flag / command                                                                     |
| ------------------------------ | ---------------------------------------------------------------------------------- |
| Continue most recent (per cwd) | `-c` / `--continue`                                                                |
| Resume by ID                   | `-r <SESSION_ID>` / `--resume <SESSION_ID>`                                        |
| Fork on resume                 | `--fork-session` (with `--resume`/`--continue`)                                    |
| New session with fixed UUID    | `-s <UUID>` / `--session-id <UUID>` (new only; use `--fork-session` when resuming) |
| Restore git state on resume    | `--restore-code`                                                                   |

**Model selection:**

```bash
grok -m grok-composer-2.5-fast "Fix the failing test"
grok agent -m grok-build stdio
grok models   # list available models
```

**Concrete examples:**

```bash
# 1. Interactive TUI with initial prompt
grok "Implement user authentication"

# 2. Headless JSON single-turn (CI / automation)
grok -p "List files in src/" --output-format json --always-approve

# 3. ACP mode for Agent Harbor scenario tests
grok agent --cli-chat-proxy-base-url http://localhost:18081/v1 stdio
```

---

### Support for custom hooks

**Yes** — Grok has first-class lifecycle hooks suitable for [Agent Time Travel](../Agent-Time-Travel.md) integration.

Hooks are shell commands or HTTP endpoints invoked at key session events. Relevant events for per-step automation:

| Event                         | When                  | Blocking?          | AH relevance                     |
| ----------------------------- | --------------------- | ------------------ | -------------------------------- |
| `PreToolUse`                  | Before tool runs      | **Yes** (can deny) | Snapshot trigger before mutation |
| `PostToolUse`                 | After successful tool | No                 | Post-step observation            |
| `Stop`                        | Agent turn ends       | No                 | Turn boundary marker             |
| `SessionStart` / `SessionEnd` | Session lifecycle     | No                 | Session boundary                 |

**Configuration locations** (merged):

| Scope         | Path                                    | Trust required                   |
| ------------- | --------------------------------------- | -------------------------------- |
| Global        | `~/.grok/hooks/*.json`                  | No                               |
| Project       | `<project>/.grok/hooks/*.json`          | Yes (`--trust` / `/hooks-trust`) |
| Claude compat | `~/.claude/settings.json` hooks section | Configurable                     |
| Cursor compat | `~/.cursor/hooks.json`                  | Configurable                     |
| Plugin        | Bundled in installed plugins            | Per-plugin                       |

**Hook environment variables** (injected into hook subprocess):

- `GROK_HOOK_EVENT`, `GROK_HOOK_NAME`, `GROK_SESSION_ID`, `GROK_WORKSPACE_ROOT`
- `CLAUDE_PROJECT_DIR` (alias for workspace root, Claude compat)

**Example global hook** (`~/.grok/hooks/snapshot.json`):

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": ".*",
        "hooks": [{ "type": "command", "command": "/usr/local/bin/ah-snapshot-trigger" }]
      }
    ]
  }
}
```

**Notes:** Project hooks require folder trust (`GROK_FOLDER_TRUST` / `[folder_trust]`). Hook failures are fail-open except explicit `deny` from `PreToolUse`. Full schema in `~/.grok/docs/user-guide/10-hooks.md`.

---

### How to skip the initial onboarding screens on first launch?

For automated / synthetic-HOME launches, pre-seed credentials and config before first run:

1. **Pre-populate `~/.grok/auth.json`** — OAuth session from `grok login --oauth` or `grok login --device-auth`, or use API key mode.
2. **Set `XAI_API_KEY`** — Bypasses browser login when no session token is active:
   ```bash
   export XAI_API_KEY="xai-..."
   grok -p "smoke test" --always-approve
   ```
3. **Headless auth for CI:**
   ```bash
   grok login --device-auth   # device-code flow, no browser on target host
   ```
4. **Skip permission prompts:** `--always-approve` or `[ui] permission_mode = "always-approve"` in `config.toml`.
5. **Skip project picker** (non-project cwd): `[hints] project_picker_disabled = true` in config or managed config.
6. **Override home directory:** `GROK_HOME=/path/to/synthetic/.grok` (or `HOME` redirection so `~/.grok` resolves under synthetic home).

**Requires M1 verification:** Exact welcome-screen behavior with synthetic HOME containing only `auth.json` + minimal `config.toml`; whether `grok agent stdio` skips TUI entirely without prompts.

---

### Checkpointing (point-in-time restore of chat + filesystem)

Grok provides **`/rewind`** — an official point-in-time restore covering **both chat and filesystem**.

| Question                | Answer                                                                                                  |
| ----------------------- | ------------------------------------------------------------------------------------------------------- |
| Official checkpointing? | **Yes** — `/rewind` command (TUI slash command); headless/API exposure **requires M1 verification**     |
| Scope                   | **Chat + filesystem** — restores file snapshots and truncates conversation                              |
| Granularity             | Per user prompt (one rewind point per prompt)                                                           |
| Storage                 | `rewind_points.jsonl` with `file_snapshots` / `after_snapshots` per `prompt_index`                      |
| Restore semantics       | User selects rewind point → files restored to snapshot state → conversation truncated to that point     |
| Filesystem guarantee    | Documented as actual file restoration from snapshots (not agent reconstruction)                         |
| Limits                  | Changes reverted are lost unless in git; snapshots are largest disk contributor for file-heavy sessions |

**Example `rewind_points.jsonl` entry:**

```json
{
  "prompt_index": 0,
  "created_at": "2026-06-29T12:20:11.718920838Z",
  "file_snapshots": {},
  "after_snapshots": {}
}
```

**Compaction checkpoints** (chat-only, not full filesystem rewind): `compaction_checkpoints/` directory for manual/auto `/compact`.

**AH implication:** Session forking may trim `chat_history.jsonl` + `updates.jsonl` and corresponding `rewind_points.jsonl` entries; validate trim tolerance in M4/M10.

---

### Session continuation (conversation resume)

| Feature                 | Mechanism                                                            |
| ----------------------- | -------------------------------------------------------------------- |
| Resume latest (per cwd) | `grok --continue` or `grok -c`                                       |
| Resume specific session | `grok --resume <SESSION_ID>` or `grok -r <SESSION_ID>`               |
| Fork on resume          | `--fork-session` creates new session ID                              |
| TUI picker              | `/resume` slash command                                              |
| CLI session management  | `grok sessions list`, `grok sessions search`, `grok sessions delete` |
| Export                  | `grok export` (Markdown transcript)                                  |
| Import                  | `grok import`                                                        |

**Persisted state:** Conversation (`chat_history.jsonl`, `updates.jsonl`), tool results, plan/TODO state (`plan.json`), rewind snapshots, token usage (`signals.json`), subagent metadata. Git worktree association optional via `--worktree`.

**vs checkpointing:** Resume continues forward from saved state; rewind restores backward to an earlier prompt's file+chat state.

---

### Where are chat sessions stored?

Base directory: **`$GROK_HOME`** if set, else **`~/.grok`**.

Layout:

```
~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/
```

- **cwd encoding:** URL-encoded absolute path (each `/` becomes a percent-encoded slash; e.g. `/home/user/project`). If encoded name exceeds 255 bytes, Grok uses a slug + hash with `.cwd` file recording the original path.
- **Session ID:** UUID v7 when Grok-generated; client may supply via `-s` / `--session-id`.
- **Cross-platform:** Same layout on Linux, macOS, Windows (home directory varies by OS).
- **Index:** `~/.grok/sessions/session_search.sqlite` for search.

**Observed path (Linux, 2026-06-29):**

<!-- cspell:disable -->

```
~/.grok/sessions/%2Fhome%2Fzahary%2Fah%2Fgrok-build-support%2Fagent-harbor/019f1370-7842-7850-84e5-068818ecf3b7/
```

<!-- cspell:enable -->

---

### What is the format of the persistent chat sessions?

**Primary files:**

| File                  | Role                                                              |
| --------------------- | ----------------------------------------------------------------- |
| `chat_history.jsonl`  | Raw messages sent to the model (user, assistant, tool, reasoning) |
| `updates.jsonl`       | ACP `session/update` stream (authoritative for resume)            |
| `events.jsonl`        | Internal telemetry (turn_started, phase_changed, first_token, …)  |
| `summary.json`        | Session metadata (title, model, timestamps, message counts)       |
| `rewind_points.jsonl` | Filesystem snapshots for `/rewind`                                |
| `signals.json`        | Token usage and counters                                          |
| `plan.json`           | TODO/task list state                                              |
| `hunk_records.jsonl`  | File edit hunks (parent sessions)                                 |
| `terminal/*.log`      | Per-tool-call terminal output captures                            |

**`chat_history.jsonl` entry types:** `system`, `user`, `assistant`, `tool_result`, `reasoning`.

**Tool-call ID fields (AHR Event Fusion correlation):**

| Location                                         | Field                   | Example                                                         |
| ------------------------------------------------ | ----------------------- | --------------------------------------------------------------- |
| `chat_history.jsonl` assistant `tool_calls[].id` | Primary correlation key | `call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC` |
| `chat_history.jsonl` `tool_result.tool_call_id`  | Result linkage          | Same ID as initiating call                                      |
| `updates.jsonl` `toolCallId`                     | ACP stream ID           | Same format in `session/update` events                          |

**Minimal examples:**

```jsonl
{"type":"user","content":[{"type":"text","text":"Fix the bug in main.rs"}]}
{"type":"assistant","content":"Reading the file.","tool_calls":[{"id":"call-abc123-composer_call_xyz","name":"Read","arguments":"{\"path\":\"main.rs\"}"}],"model_id":"grok-composer-2.5-fast"}
{"type":"tool_result","tool_call_id":"call-abc123-composer_call_xyz","content":"fn main() { ... }"}
```

```jsonl
{
  "timestamp": 1782737568,
  "method": "session/update",
  "params": {
    "sessionId": "019f1370-...",
    "update": {
      "sessionUpdate": "tool_call",
      "toolCallId": "call-abc123-composer_call_xyz",
      "title": "Read",
      "rawInput": {
        "path": "main.rs"
      }
    }
  }
}
```

**Trim feasibility:** JSONL append-only format can be surgically trimmed at line boundaries. **Requires M1/M4 verification** that Grok tolerates truncated `chat_history.jsonl` + `updates.jsonl` on `--resume`.

---

### Reverse-engineering policy for session formats

Per template policy, M1+ will:

1. Record minimal sessions via `grok -p` and `grok agent stdio` against LLM API Proxy.
2. Capture all files under `<session-uuid>/` with version pin `0.2.73`.
3. Attempt surgical trim at tool-call boundaries using `tool_calls[].id` / `tool_call_id` alignment.
4. Relaunch with `--resume` and document tolerance per version in `specs/Research/Grok-Session-File-Format.md` (M4).

---

### How to run the agent with a set of MCP servers?

**Global config:** `~/.grok/config.toml` under `[mcp_servers.<name>]`.

**Project config:** `./.grok/config.toml` (committed, shared with team).

**CLI management:**

```bash
# stdio server
grok mcp add filesystem -- npx -y @modelcontextprotocol/server-filesystem /path/to/dir

# stdio with env
grok mcp add postgres -e DATABASE_URL=postgres://localhost/example_db -- npx -y @modelcontextprotocol/server-postgres

# remote HTTP
grok mcp add --transport http sentry https://mcp.sentry.dev/mcp

# remote with auth header
grok mcp add --transport http api https://mcp.example.com/mcp --header "Authorization: Bearer TOKEN"

# project scope
grok mcp add --scope project github -- npx -y @modelcontextprotocol/server-github

grok mcp list
grok mcp doctor
grok mcp remove <name>
```

**Config TOML example (stdio):**

```toml
[mcp_servers.my-server]
command = "/path/to/server"
args = ["--flag", "value"]
env = { API_KEY = "sk-..." }
enabled = true
startup_timeout_sec = 30
```

**Config TOML example (HTTP):**

```toml
[mcp_servers.remote-api]
url = "https://mcp.example.com/api"
headers = { "Authorization" = "Bearer token" }
```

**Transports:** `stdio` (default), `http`, `sse`.

**Compat imports:** Grok scans Claude (`~/.claude/`) and Cursor MCP configs by default; disable via `[compat.<vendor>]` MCP import flags or the `GROK_CLAUDE_*` / `GROK_CURSOR_*` MCP-enable env vars documented in bundled `05-configuration.md`.

**AH launch:** Pass pre-built `config.toml` into synthetic `GROK_HOME`; no dedicated `--mcp` CLI flag on main `grok` command.

---

### Credentials

**Primary paths:**

| File                  | Purpose                                     |
| --------------------- | ------------------------------------------- |
| `~/.grok/auth.json`   | OAuth/session tokens (mode-dependent keys)  |
| `~/.grok/config.toml` | User settings, MCP servers, model overrides |
| `GROK_HOME`           | Override base directory (default `~/.grok`) |

**`auth.json` schema (observed v0.2.73):**

- Top-level keys are provider-scoped strings, e.g. `https://auth.x.ai::<client-id>` (OAuth via `auth.x.ai`).
- Values contain token fields (access/refresh/expiry) — **requires M3** for full field-level documentation.
- File mode: `0600` (user read/write only).

**Authentication methods:**

| Method            | Command / env                                       | Notes                                                                             |
| ----------------- | --------------------------------------------------- | --------------------------------------------------------------------------------- |
| OAuth (default)   | `grok login` / `grok login --oauth`                 | Browser flow via `auth.x.ai`                                                      |
| Device code       | `grok login --device-auth`                          | Headless/CI                                                                       |
| API key           | `XAI_API_KEY` env                                   | From [console.x.ai](https://console.x.ai); takes precedence when no session token |
| OIDC (enterprise) | `GROK_OIDC_ISSUER`, `GROK_OIDC_CLIENT_ID` in config | Custom IdP                                                                        |
| External provider | `GROK_AUTH_PROVIDER_COMMAND`                        | stdout → auth.json                                                                |
| Logout            | `grok logout`                                       | Clears cached credentials                                                         |

**Credential resolution order** (per docs): `api_key` → `env_key` → signed-in session token → `XAI_API_KEY`.

**Other credential-related env vars:**

| Variable                                   | Purpose                                    |
| ------------------------------------------ | ------------------------------------------ |
| `XAI_API_KEY`                              | API key for inference and headless auth    |
| `GROK_OIDC_ISSUER` / `GROK_OIDC_CLIENT_ID` | Enterprise SSO                             |
| `GROK_AUTH_PROVIDER_COMMAND`               | External auth binary                       |
| `GROK_AUTH_EXPIRED`                        | Set when Grok re-runs provider for refresh |
| `GROK_AUTH_EARLY_INVALIDATION_SECS`        | Proactive refresh window                   |

---

### API Endpoint Overrides (LLM API Proxy)

Grok routes inference through xAI's CLI chat proxy by default. Override for Agent Harbor LLM API Proxy:

| Mechanism               | Flag / env                          | Default                              |
| ----------------------- | ----------------------------------- | ------------------------------------ |
| CLI chat proxy          | `--cli-chat-proxy-base-url <URL>`   | `https://cli-chat-proxy.grok.com/v1` |
| Env (chat proxy)        | `GROK_CLI_CHAT_PROXY_BASE_URL`      | Same as default                      |
| Public xAI API          | `--xai-api-base-url <URL>`          | Production xAI API base              |
| WebSocket (agent relay) | `--grok-ws-url`, `--grok-ws-origin` | For `grok agent headless`            |

**AH adapter mapping:** `--llm-api` → set `GROK_CLI_CHAT_PROXY_BASE_URL` or pass `--cli-chat-proxy-base-url` on `grok agent` invocation.

**Example proxy launch:**

```bash
export GROK_CLI_CHAT_PROXY_BASE_URL="http://127.0.0.1:18081/v1"
grok -p "hello" --output-format json

grok agent --cli-chat-proxy-base-url http://127.0.0.1:18081/v1 stdio
```

---

### Monitoring Transport Policy

Per [Monitoring-Transport-Trust-and-Proxy-Research.md](Monitoring-Transport-Trust-and-Proxy-Research.md) and Rust/native agent guidance (Codex-class):

**Production inference hosts (MITM capture targets):**

| Host                      | Role                                                  | MITM policy                                              |
| ------------------------- | ----------------------------------------------------- | -------------------------------------------------------- |
| `cli-chat-proxy.grok.com` | Default CLI inference (chat completions)              | **Capture** — primary production path                    |
| `api.x.ai`                | Public xAI API (custom models / `--xai-api-base-url`) | **Capture** — when custom endpoint used                  |
| `auth.x.ai`               | OAuth login, token refresh                            | **Forward only** — do not MITM; preserve real TLS to IdP |
| `grok.com`                | Telemetry, trace upload (optional)                    | Forward only / out of scope for inference capture        |

**Runtime class:** Rust native binary (like Codex). Do **not** assume `NODE_EXTRA_CA_CERTS`.

**Recommended monitoring modes (priority order):**

1. **Explicit base-URL override** (`GROK_CLI_CHAT_PROXY_BASE_URL` / `--cli-chat-proxy-base-url`) — preferred for test-server and controlled capture; routes inference to LLM API Proxy without touching OAuth.
2. **AH integrated MITM** (`llm-api-proxy raw-tls-mitm-launch`) — production transparent capture; validate trust injection empirically in M1/M17.
3. **mitmproxy-local** / **mitmproxy-connect** — smoke-test oracle per `just test-mitm-grok` (M17).

**Trust injection candidates (requires M1 verification per binary):**

| Variable                 | Applicability                                                   |
| ------------------------ | --------------------------------------------------------------- |
| `SSL_CERT_FILE`          | Linux Rust/TLS — combined system + session CA bundle            |
| `CURL_CA_BUNDLE`         | curl-based helper paths                                         |
| Connect-redirection shim | AH `raw-tls-mitm-launch` native path (preferred for production) |

**Initial transport policy table entry (proposed):**

```toml
[agent_transport.grok]
monitoring_mode = "explicit_proxy"       # explicit_proxy | local_capture | transparent_redirect
proxy_capability = "confirmed"           # --cli-chat-proxy-base-url documented
trust_injection = ["openssl_bundle"]     # validate in M1; not node_extra_ca
requires_no_proxy = ["localhost", "127.0.0.1", "::1"]
transparent_capture = "off"              # enable after M1 smoke test
forward_only_hosts = ["auth.x.ai"]
```

**Degraded monitoring:** `ah grok --no-monitoring` → `event_fusion: session-files-only` (session watcher on `chat_history.jsonl` without `LlmRequest` capture).

---

### Agent Harbor Output Options Mapping

| AH Option                     | Grok Native Option                         | Notes                                     |
| ----------------------------- | ------------------------------------------ | ----------------------------------------- |
| `--output-format=text`        | (default) `grok [PROMPT]`                  | Full TUI, alternate screen                |
| `--output-format=basic-text`  | `--no-alt-screen`                          | Inline TUI without alt-screen animations  |
| `--output-format=json`        | `-p PROMPT --output-format json`           | Headless; single-turn                     |
| `--output-format=stream-json` | `-p PROMPT --output-format streaming-json` | Headless streaming                        |
| `--non-interactive`           | `-p` / `--single` or `grok agent stdio`    | Exits after turn (headless) or ACP-driven |
| `--output-flavor=native`      | (native formats above)                     | Default                                   |
| `--output-flavor=ah`          | Normalized by AH layer                     | AH output normalization                   |

**Supported Combinations:**

| Output Format | Output Flavor | Non-Interactive | Supported | Grok Args                                             | Fallback        |
| ------------- | ------------- | --------------- | --------- | ----------------------------------------------------- | --------------- |
| text          | native        | no              | ✓         | `grok [PROMPT]`                                       | —               |
| basic-text    | native        | no              | ~         | `grok --no-alt-screen [PROMPT]`                       | text            |
| json          | native        | yes             | ✓         | `grok -p "..." --output-format json --always-approve` | —               |
| stream-json   | native        | yes             | ✓         | `grok -p "..." --output-format streaming-json`        | json            |
| text          | native        | yes             | ✗         | —                                                     | Use ACP or `-p` |
| \*            | ah            | \*              | ✓         | AH normalization                                      | —               |

**ACP mode output:** When `--acp` requested, AH uses `grok agent stdio`; output format controlled via ACP `session/update` stream, not `--output-format`.

**Requires M1 verification:** Exact JSON schema for `--output-format json` and `streaming-json` events; fallback behavior with `--strict-output-spec`.

---

### Known issues and quirks

- **Closed source** — No vendor submodule; session format may change between `0.2.x` releases without upstream notice.
- **Distinct from browser Grok** — Electron `grok` chat adapter is unrelated; do not reuse browser credential/cookie paths.
- **Rust TLS stack** — Per-process CA injection unconfirmed; MITM requires M1 empirical validation (see Codex precedent).
- **OAuth isolation** — Must forward `auth.x.ai` untouched; only override inference proxy URL.
- **Session ID semantics** — `--session-id` creates new sessions only; resuming requires `--resume`/`--continue`.
- **Leader process** — `grok agent --leader` shares backend via `~/.grok/leader.sock`; AH should use `--no-leader` or isolated `GROK_HOME` for test isolation.
- **Permission prompts** — Use `--always-approve` in automation; `[ui] permission_mode = "always-approve"` in config.
- **Subagents** — Parent sessions store `subagents/<id>/meta.json`; child sessions are separate session directories.
- **Tool ID format** — IDs embed tool name suffix (`-composer_call_*`, etc.); parser must use full string for fusion correlation.
- **No Nix entry in repo** — `nix/package-sets/tools.nix` does not yet list `grok` (M15).

---

## ACP Mode for Integration Testing

Grok implements the Agent Client Protocol over stdio via `grok agent stdio`.

**Observed ACP surface (from `updates.jsonl`):**

| Method / event                           | Description                                         |
| ---------------------------------------- | --------------------------------------------------- |
| `session/update` + `user_message_chunk`  | User prompt streaming                               |
| `session/update` + `agent_thought_chunk` | Reasoning blocks                                    |
| `session/update` + `agent_message_chunk` | Assistant text                                      |
| `session/update` + `tool_call`           | Tool invocation (`toolCallId`, `title`, `rawInput`) |
| `session/update` + `tool_call_update`    | Tool progress/completion                            |

**Proxy configuration for ACP:**

```bash
export GROK_CLI_CHAT_PROXY_BASE_URL="http://localhost:18081/v1"
export XAI_API_KEY="test-key"   # or pre-seed auth.json
grok agent stdio
```

**Requires M1 verification:** Full ACP method list (`initialize`, `session/new`, `session/prompt`, …), handshake compatibility with `acp-client-runs-scenario`, and model listing via ACP vs `grok models`.

---

## Local Run Instructions

```bash
# Version check
grok --version
# grok 0.2.73 (9ff14c43bb)

# Smoke test (requires credentials)
export XAI_API_KEY="xai-..."
grok -p "Reply with exactly: ok" --output-format json --always-approve

# ACP smoke (manual)
grok agent stdio
# Send ACP initialize JSON-RPC on stdin

# Inspect discovered config for cwd
grok inspect

# List sessions
grok sessions list
```

---

## References

- [Grok-Build-Integration.milestones.org](../Grok-Build-Integration.milestones.org) — integration campaign
- [Monitoring-Transport-Trust-and-Proxy-Research.md](Monitoring-Transport-Trust-and-Proxy-Research.md) — MITM/trust policy
- [AHR-Event-Fusion.md](../AHR-Event-Fusion.md) — `tool_use_id` correlation requirements
- [OpenCode.md](OpenCode.md) — reference ACP-first integration spec
- Bundled docs: `~/.grok/docs/user-guide/{02-authentication,07-mcp-servers,10-hooks,14-headless-mode,17-sessions}.md`
- xAI API keys: <https://console.x.ai>
