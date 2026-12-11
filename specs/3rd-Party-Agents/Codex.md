<!-- cspell:words Starlark mcp_elicitations agentskills -->

# Codex CLI Integration Notes

## Overview

- **Website:** <https://developers.openai.com/codex>
- **Documentation:**
  - Codex CLI docs hub: <https://developers.openai.com/codex/cli>
  - Codex CLI reference: <https://developers.openai.com/codex/cli/reference>
  - OSS (repo) docs (raw markdown): <https://github.com/openai/codex/tree/main/docs>
- **Source/GitHub:** <https://github.com/openai/codex>
- **Version tested:** Codex CLI rust-v0.73.0 (0.73.0) - latest GitHub release as of Dec 15, 2025
- **Short description:** Codex CLI is an open-source coding agent from OpenAI that runs locally in your terminal, can read/modify code, and can be used interactively (TUI) or in non-interactive automation mode (`codex exec`).

### Task start-up commands

Codex supports both interactive TUI mode and non-interactive automation mode with flexible options for output formatting and session management.

### Direct prompt on the CLI

Interactive TUI with an initial prompt:

```bash
codex "fix lint errors"
```

### Interactive vs non-interactive mode

- **Interactive mode** (default): `codex` or `codex "prompt"`
- **Non-interactive mode** (automation): `codex exec "prompt"`

### Human-readable vs machine-readable output

- `codex exec` defaults to streaming activity to **stderr** and printing only the final agent message to **stdout** (easy piping)
- `codex exec --json` streams events to stdout as **JSON Lines (JSONL)** while the agent runs
- `codex exec --output-schema <schema.json>` requests **structured JSON output** based on a JSON Schema
- Can be combined with `-o/--output-last-message` to only emit the final JSON

### Resuming previous sessions

**Interactive session resume:**

- `codex resume` opens a session picker UI
- `codex resume --last` resumes most recent
- `codex resume <SESSION_ID>` resumes by id

**Non-interactive (`exec`) session resume:**

- `codex exec resume --last "follow-up prompt"`
- Note: Only conversation context is preserved; flags must be re-passed

### Model selection

- Set model via config: `model = "gpt-5"` in `~/.codex/config.toml`
- Or via CLI: `codex --model gpt-5`
- Config overrides: `codex --config key=value` (TOML value syntax)
- Profiles are files: `codex --profile <name>` layers `$CODEX_HOME/<name>.config.toml` over `config.toml`. Since 0.134, `[profiles.<name>]` tables and the `profile = "<name>"` key are no longer read (the local `codex --help` names this `CONFIG_PROFILE_V2`). Source: <https://learn.chatgpt.com/docs/config-file/config-advanced>, checked 2026-12-04

### Concrete examples

```bash
# 1) Interactive TUI start with an initial prompt
codex "Carefully review this repo, and propose 3 high impact well-scoped PRs"
```

```bash
# 2) Non-interactive automation run with machine-readable streaming JSONL
codex exec --json "count the total number of lines of code in this project"
```

```bash
# 3) Resume last non-interactive exec session with a follow-up task
codex exec "Review the change, look for use-after-free issues"
codex exec resume --last "Fix use-after-free issues"
```

## Support for custom hooks

### Lifecycle hooks and compaction (0.154.0)

Besides `notify`, Codex 0.154.0 runs lifecycle command hooks (`PreToolUse`,
`PostToolUse`, `PreCompact`, `PostCompact`, `SessionStart`, `Stop`, ...)
configured under `[hooks]` in a config layer or a `hooks.json`
(`codex-rs/config/src/hook_config.rs`). A hook outside a managed layer runs only
once **trusted**: `hooks.state."<source>:<event_key>:<group>:<handler>".trusted_hash`
must equal the hook's normalised-identity hash (`codex-rs/hooks/src/engine/discovery.rs`,
`hook_hash`). For `-c` overrides the source is `/<session-flags>/config.toml`.
Agent Harbor passes its compaction observer hooks as one `-c hooks={...}` override
together with their trust state (`ah_agents::agent_compaction::launch`), rather
than `--dangerously-bypass-hook-trust`, which would also run any hook a repository
ships. `PreCompact` and `PostCompact` carry `trigger` (`manual` / `auto`).

### Hook trust follows a relocated `CODEX_HOME`

The user's own hooks (`$CODEX_HOME/hooks.json`, `[hooks]` in
`$CODEX_HOME/config.toml`) are trusted under keys naming those files by
absolute path, `CODEX_HOME` canonicalized (`codex-rs/utils/home-dir`). When
Agent Harbor runs Codex with a `CODEX_HOME` other than the one the user
reviewed their hooks in, holding the same files, every trusted hook would
have a new key and no state: Codex 0.165 then opens "Hooks need review" at
the start of an interactive session (`codex-rs/tui/src/startup_hooks_review.rs`)
and a non-interactive one skips the hooks. Three launches do this: an isolated
session home, which copies the user's `config.toml` into its `.codex`; a
remote-mode launch on a held login, whose session-scoped `held-login-<id>/`
links every entry of the prepared directory
([Placeholder logins](../Remote-LLM-Proxy-Placeholder-Logins.md), decision
Q101); and a local host-home launch with a stored account, whose projection
`.codex` links every entry of the caller's but `auth.json`
([Credentials-Management.md § Stored accounts with the host HOME](../Credentials-Management.md#stored-accounts-with-the-host-home),
decision Q109).

All three carry the user's trust with them (`ah_agents::codex_hook_trust`): each
`hooks.state` entry of the relocated `config.toml` whose source is
`config.toml` or `hooks.json` directly in the directory the files came from
(the prepared directory, the user's `~/.codex` or an explicit `CODEX_HOME`)
is re-keyed onto the same file in the relocated home, its recorded hash
unchanged, and handed to Codex in the session-flags layer, merged into the
launch's one `-c hooks={…}` override. Codex bridged through `codex-acp` (an
ACP client's agent, on a held login or in an isolated session home) gets the
same entries in the bridge's `CODEX_CONFIG` JSON object instead, under
`hooks.state`, because the bridge starts `codex app-server` without passing
on any `-c` and sends that object as the `config` of every thread, which
Codex applies in the same layer; an object the launch already passes is
kept and its entries win (decision Q127 of
[Placeholder logins](../Remote-LLM-Proxy-Placeholder-Logins.md#decisions);
`@agentclientprotocol/codex-acp` 1.0 and later, not the deprecated
`@zed-industries/codex-acp`). Nothing is written, and only a hook
whose identity is exactly the one the user trusted runs; a new or changed
hook, and every hook a repository ships, still needs review. A host-home
launch on the caller's own `CODEX_HOME` needs no carry. Agent Harbor's own
`-c` hooks are trusted as described above, and on Codex 0.165 a plain
launch installs none (the notification hook is verified for 0.162.1 only).

Compaction is triggered by `/compact` in the TUI or `thread/compact/start` on the
app-server, and is reported as a `contextCompaction` thread item. `compact_prompt`
replaces the summarization prompt of a **local** compaction; with a provider that
compacts remotely (the built-in OpenAI provider, Azure) Codex sends a
`compaction_trigger` Responses request (or, with `remote_compaction_v2` disabled,
`POST /responses/compact`) that does not carry it. See
[Persistent Agents](../Persistent-Agents.md#bounding-an-accumulating-agent-compaction).

### notify

Codex provides an **official notification hook mechanism** via the `notify` configuration option. You can configure an external command to run when Codex emits supported events, and Codex passes a **JSON payload** to that command.

### Configuration

In `~/.codex/config.toml`:

```toml
notify = ["python3", "/path/to/notify.py"]
```

### What you can implement (for Agent Time Travel)

The `notify` hook is invoked on `agent-turn-complete` events, making it suitable for per-turn checkpointing:

- Snapshot git state
- Copy/serialize session logs
- Export telemetry
- Write your own "time travel index" keyed by session/thread id

### Limitations

The current event coverage is **(today) only** `agent-turn-complete`, not "after every tool call" or "after every file modification." This is best treated as **per turn** (agent step/turn) rather than per low-level action.

### Hook configuration surface (current docs)

Source: <https://learn.chatgpt.com/docs/hooks>, checked 2026-12-04.

- **Locations:** `/etc/codex/hooks.json`, `$CODEX_HOME/hooks.json`, `.codex/hooks.json` (trusted projects only), `[hooks]` in any `config.toml` layer, plugins, `requirements.toml` (admin), and `-c hooks={…}`.
- **Events:** `PreToolUse`, `PermissionRequest`, `PostToolUse`, `PreCompact`, `PostCompact`, `UserPromptSubmit`, `SubagentStart`, `SubagentStop`, `Stop`, `PreModelRequest`, `PostModelRequest`, `Interrupt`, `SessionStart`, `SessionEnd`.
- **Shape:** the Claude Code shape (event → `{matcher, hooks:[…]}`). Only `command` and `mcp_tool` handlers run; `prompt` and `agent` handlers are parsed and skipped. Exit code 2 blocks the events that can block; `PreToolUse` cannot answer `ask`.
- **Trust:** every non-managed hook must be trusted by hash (`/hooks` in the TUI, or `--dangerously-bypass-hook-trust`), as described above.
- **Switches:** `features.hooks` (`codex_hooks` is the deprecated name) and `allow_managed_hooks_only`. The legacy `notify = [argv]` below still works.

## Configuration concepts

Source pages under <https://learn.chatgpt.com/docs/> (`developers.openai.com/codex/*` redirects there with 308), checked 2026-12-04. Shared Agent Configuration ([Shared-Agent-Configuration/README.md](../Shared-Agent-Configuration/README.md)) translates its neutral values into these surfaces.

### Custom prompts (deprecated)

`~/.codex/prompts/*.md`, top level only, no project scope. Frontmatter `description`, `argument-hint`; placeholders `$1`–`$9`, `$ARGUMENTS`, named `$UPPER` (passed as `KEY=value`) and `$$`. Invoked as `/prompts:<name>`. The docs mark the feature deprecated in favour of skills. Source: <https://learn.chatgpt.com/docs/custom-prompts>.

### Instruction files

Global `$CODEX_HOME/AGENTS.override.md`, else `$CODEX_HOME/AGENTS.md` (the first non-empty one). Project: from the project root (`project_root_markers`, default the git root) down to the cwd, at most one file per directory: `AGENTS.override.md`, then `AGENTS.md`, then `project_doc_fallback_filenames`. `project_doc_max_bytes` caps the combined size (default 32 KiB). `model_instructions_file` replaces these instructions; `developer_instructions` adds to them (Agent Harbor's system-prompt delivery uses `-c developer_instructions=…`). Source: <https://learn.chatgpt.com/docs/agent-configuration/agents-md>.

### Custom agents (subagents)

TOML, one agent per file, in `~/.codex/agents/` and `.codex/agents/`. Required: `name`, `description`, `developer_instructions`. Optional: `model`, `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity`, `features.*=false`, `skills.*`. A custom agent cannot override `sandbox_mode`, `approval_policy`, `model_provider` or `mcp_servers`. A custom agent named like a built-in (`default`, `worker`, `explorer`) replaces it. `[agents]` holds `enabled`, `default_subagent_model`, `default_subagent_reasoning_effort` and `max_concurrent_threads_per_session`. Source: <https://learn.chatgpt.com/docs/agent-configuration/subagents>.

### Command rules (Starlark)

`~/.codex/rules/*.rules` and `.codex/rules/` (trusted projects only) hold Starlark `prefix_rule(pattern, decision = "allow" | "prompt" | "forbidden", justification, match, not_match)` calls. They are command policy, not instructions. Source: <https://learn.chatgpt.com/docs/agent-configuration/rules>.

### Approval policy, sandbox and permission profiles

- `approval_policy` takes `on-request`, `never`, or `{ granular = { sandbox_approval, rules, mcp_elicitations, request_permissions, skill_approval } }`. `untrusted` is unsupported and `on-failure` is deprecated; the local `codex -a` offers only `on-request` and `never`. `approvals_reviewer = "auto_review"` (or `--approve-for-me`) lets a reviewer model answer.
- `sandbox_mode`: `read-only`, `workspace-write`, `danger-full-access`, with `sandbox_workspace_write.{network_access, writable_roots, …}`.
- **Permission profiles** replace the pair: `default_permissions = ":read-only" | ":workspace" | ":danger-full-access"` or a named `[permissions.<name>]` (`extends`, `filesystem`, `network.*`). Do not combine a permission profile with `sandbox_mode`.
- Agent Harbor's unrestricted launch passes `--dangerously-bypass-approvals-and-sandbox`; its restricted launch passes `--sandbox workspace-write` and, for the TUI only, `--ask-for-approval on-request` (`codex exec` forces `never`).

Source: <https://learn.chatgpt.com/docs/config-file/config-reference>.

### Settings layers

`$CODEX_HOME/config.toml` (default `~/.codex/config.toml`); `.codex/config.toml` in a project applies only when the project is trusted (`projects.<path>.trust_level`) and cannot set the provider, `notify`, profiles or `otel`; `requirements.toml` is the admin layer. `-c key=value` overrides any key for one run; `--enable`/`--disable` toggle features. Source: <https://learn.chatgpt.com/docs/config-file/config-reference>.

## How to skip the initial onboarding screens on first launch of the agent?

Codex CLI's "first run" friction is mainly **authentication prompts**. Official ways to bypass those in automated test/integration contexts:

### 1. Pre-seed credentials by provisioning `auth.json`

- Codex stores credentials at `$CODEX_HOME/auth.json`
- Defaults:
  - macOS/Linux: `~/.codex/auth.json`
  - Windows: `%USERPROFILE%\.codex\auth.json`
- If `auth.json` is already present, you avoid the interactive sign-in flow on launch
- Typical automation approach: authenticate once, then copy `auth.json` into your test environment/container

### 2. Non-interactive API key login

Authenticate with an OpenAI API key without putting the key in shell history:

```bash
printenv OPENAI_API_KEY | codex login --with-api-key
```

### 3. Force API-key auth method via config

In `~/.codex/config.toml`, set:

```toml
preferred_auth_method = "apikey"
```

Or one-shot: `codex --config preferred_auth_method="apikey"`

### 4. For headless automation with `codex exec`, bypass stored login

`codex exec` supports `CODEX_API_KEY` as an override (explicitly noted as **only supported in `codex exec`**), which can eliminate any interactive login dependency in CI.

### 5. Automation-friendly login check

`codex login status` exits 0 when credentials are present (useful in scripts to decide whether to provision `auth.json` before starting).

### Headless machines note

The ChatGPT login flow involves a local server on `localhost:1455`. The official workaround is to authenticate locally and copy `auth.json`, or to port-forward `1455` over SSH.

## Checkpointing (point-in-time restore of chat + filesystem)

### Does the tool have official checkpointing?

**No.** No single "checkpoint/restore" feature is documented as a first-class mechanism that _guarantees_ restoring both chat and filesystem to an earlier point in time. The official docs instead recommend using **git checkpoints** before/after tasks for rollback.

### What exists that is adjacent / useful?

1. **Conversation persistence (chat/tool logs)**
   - Codex stores transcripts/sessions locally and supports `codex resume` to continue earlier conversations
   - These are persisted as "rollout" JSONL files

2. **Experimental git-based checkpointing via ghost commits**
   - Codex exposes an experimental feature flag `features.ghost_commit` described as "Create a ghost commit on each turn"
   - Recent releases explicitly mention "Support ghost commits in config" and "ghost snapshot v2 for improved session capture"

### Scope / granularity

- The documented ghost commit feature is explicitly **per turn**
- The docs do **not** specify that restoring a past ghost commit automatically restores chat context; you would typically pair git restore with `codex resume` (conversation) manually

### Restore semantics

- **Conversation resume is supported** (interactive and exec), but `codex exec resume` explicitly states that **only conversation context is preserved** and you must re-provide flags
- **Filesystem restore is not guaranteed by a "checkpoint restore" command** in the official docs; the recommended rollback mechanism is git

### Operational notes

- If you adopt ghost commits/checkpoints, it's still git under the hood (so performance/storage is repo-dependent)
- If you need strict point-in-time filesystem restoration aligned with conversation state, you'll likely need to implement it yourself by combining:
  - `notify` hook (per turn)
  - git commits or snapshots (your tooling; optionally Codex ghost commits)
  - persisted rollout logs + resume ids

## Session continuation (conversation resume)

This is distinct from checkpointing (filesystem restore).

### Interactive sessions

- `codex resume` opens a picker of recent interactive sessions
- `codex resume --last` resumes the most recent session
- `codex resume <SESSION_ID>` resumes a specific run
- `codex resume` accepts the same global flags as `codex` (including model/sandbox overrides)

**Persisted context:** Conversation transcript is persisted locally; resume reopens earlier thread.

### Non-interactive (`exec`) sessions

Resume with:

```bash
codex exec resume --last "<follow-up prompt>"
```

**Limitation:** `codex exec resume` preserves **only conversation context**; you must pass flags again to customize behavior (model, sandbox, etc.).

## Where are chat sessions stored?

Codex stores session logs under `$CODEX_HOME/sessions/...`.

`$CODEX_HOME` defaults:

- macOS/Linux: `~/.codex`
- Windows: `%USERPROFILE%\.codex`

From official docs and repo issues, rollout paths commonly look like:

- **macOS/Linux (default):** `~/.codex/sessions/...`
- **Windows (default):** `%USERPROFILE%\.codex\sessions\YYYY\MM\DD\rollout-....jsonl`

**Practical note:** If you need test isolation, set `CODEX_HOME` to a temp directory so sessions/config/auth don't collide across test runs.

## What is the format of the persistent chat sessions?

Codex sessions are persisted as **JSON Lines (JSONL)** "rollout" files, typically named like `rollout-{timestamp}-{conversationId}.jsonl`.

Each rollout file has a **first line** with `type` = `session_meta`, and it includes a `cwd` field (useful for mapping sessions to repos).

### Example snippet (JSONL)

Below is an official example of the JSONL event stream format emitted by `codex exec --json`:

```jsonl
{"type":"thread.started","thread_id":"0199a213-81c0-7800-8aa1-bbab2a035a53"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"**Searching for README files**"}}
{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"Yep  there's a `README.md` in the repository root."}}
{"type":"turn.completed","usage":{"input_tokens":24763,"cached_input_tokens":24448,"output_tokens":122}}
```

### Would it be easy to trim a session to a point in time?

- **Mechanically:** JSONL is easy to truncate at a line boundary
- **Operationally:** Resume behavior depends on internal IDs stored inside the JSONL; the CLI does not support manually setting session IDs / rollout filenames, and resume relies on the original ID stored in the JSONL

So trimming may work for "viewing" or "tooling," but you should validate resume behavior after any surgical edits.

## Reverse engineering policy for session formats

If you treat the on-disk format as partially undocumented and want robust integration, here's a careful workflow aligned with what Codex already exposes:

### 1. Generate a minimal session

Run a tiny interactive session (e.g., ask it to summarize `README.md`) and exit, or run a non-interactive `codex exec` command.

### 2. Locate the rollout file

Look under `$CODEX_HOME/sessions/&` (defaults described above).

### 3. Inspect filename + header/meta

Expect `rollout-{timestamp}-{conversationId}.jsonl` and that the first record is `session_meta` containing `cwd`.

### 4. Determine serialization

Confirm it is JSONL (one JSON object per line). This is consistent with Codex's own JSONL streaming mode and rollout naming in issues.

### 5. Attempt a surgical trim

- Backup the rollout file
- Truncate to the end of a `turn` boundary (you'll typically see repeated "turn started/completed" or item boundaries depending on the exact on-disk schema version)

### 6. Validate by resuming

Use `codex resume <SESSION_ID>` (interactive) or `codex exec resume --last` (exec mode) to see what Codex accepts. Remember: you cannot override session IDs/rollout IDs via flags; they're auto-generated.

### 7. Per-version notes

Keep notes per Codex release (formats can change; releases are frequent and explicitly mention session-capture changes like "ghost snapshot v2").

## How to run the agent with a set of MCP servers?

Codex is an MCP client and can be configured to connect to MCP servers via `~/.codex/config.toml` (shared between CLI and IDE extension).

### Global vs project-scoped

- MCP servers are `[mcp_servers.<id>]` tables in `$CODEX_HOME/config.toml` (default `~/.codex/config.toml`); `codex mcp` manages them.
- A project's `.codex/config.toml` may declare them too, but Codex reads that layer only for a trusted project (`[projects."<path>"] trust_level = "trusted"`). Source: <https://learn.chatgpt.com/docs/config-file/config-reference>, checked 2026-12-04.
- Agent Harbor isolates MCP configuration by writing it into the session's `CODEX_HOME`; Codex has no `CODEX_CONFIG_DIR` variable.

### Configuration format

MCP servers are declared in TOML format under `[mcp_servers.<name>]` sections. The transport type is inferred from which fields are present:

- **STDIO transport**: Identified by presence of `command` field
- **HTTP transport**: Identified by presence of `url` field

### STDIO-based MCP server configuration

Basic STDIO server example in `config.toml`:

```toml
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

STDIO server with environment variables and tool filtering:

```toml
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env_vars = ["GITHUB_PERSONAL_ACCESS_TOKEN", "STATIC_TOKEN"]
tool_timeout_sec = 30
enabled_tools = ["repo-sync", "pull-request"]
```

**Environment variable handling:**

- Environment variables for STDIO servers are listed in the `env_vars` array
- Actual values are set via the process environment (not in the config file)
- This allows secrets to be passed through environment variables without writing them to disk
- Agent Harbor resolves `${VAR_NAME}` references in the environment to their actual values

### HTTP-based MCP server configuration

Basic HTTP server example:

```toml
[mcp_servers.weather]
url = "http://localhost:8080"
bearer_token_env_var = "API_KEY"
tool_timeout_sec = 60
```

HTTP server with custom headers:

```toml
[mcp_servers.my_http_server]
url = "https://mcp.example.com"
bearer_token_env_var = "MCP_BEARER_TOKEN"
enabled = true

[mcp_servers.my_http_server.http_headers]
X-Region = "us-east-1"
X-Custom-Header = "value"
```

**Authentication handling:**

- Bearer tokens are referenced via `bearer_token_env_var` (specifies the environment variable name)
- Additional HTTP headers can be set in the `http_headers` table
- Authorization headers with `Bearer ${VAR_NAME}` syntax are automatically extracted to `bearer_token_env_var`

### Tool filtering and timeouts

All MCP servers support:

- `enabled_tools = ["tool1", "tool2"]` - Allowlist of specific tools to enable
- `disabled_tools = ["tool3"]` - Denylist of tools to disable
- `tool_timeout_sec = 30` - Timeout in seconds for tool execution (converted from milliseconds in Agent Harbor)

### Enabling the Rust MCP client

Agent Harbor automatically enables the Rust MCP client feature when configuring MCP servers:

```toml
[features]
rmcp_client = true
```

This experimental feature flag enables OAuth support for HTTP MCP servers and improves MCP client functionality.

### CLI-based management / running Codex as an MCP server

- Codex can also be run as an MCP **server** via `codex mcp-server`
- Docs mention using `codex mcp` to add/list/get/remove MCP server launchers in config

### Agent Harbor integration notes

When Agent Harbor launches Codex with MCP servers:

1. **Isolated configuration**: Creates a dedicated `.codex` directory in the agent's home directory
2. **Config generation**: Automatically generates `config.toml` with all MCP server definitions
3. **Environment isolation**: Sets `CODEX_CONFIG_DIR` to use the isolated config directory
4. **Secret handling**: Resolves environment variable references (e.g., `${GITHUB_PAT}`) before spawning the agent
5. **Transport detection**: Automatically determines STDIO vs HTTP based on provided configuration fields
6. **Timeout conversion**: Converts millisecond timeouts to seconds for Codex compatibility

## Credentials

### Primary credential storage

Credentials are stored in `$CODEX_HOME/auth.json`. Defaults:

- macOS/Linux: `~/.codex/auth.json`
- Windows: `C:\Users\USERNAME\.codex\auth.json`

### Settings/config storage

Main config: `~/.codex/config.toml` (shared by CLI + IDE extension)

### Environment variables relevant to auth

- `OPENAI_API_KEY` is used for API-key auth workflows (and is piped into `codex login --with-api-key`)
- `CODEX_API_KEY` can override the API key for **`codex exec` only**
- `CODEX_HOME` controls where Codex reads/writes config/auth/logs/sessions

### Headless/CI credential provisioning

Officially supported approach: authenticate once (on a machine with browser access) and copy `$CODEX_HOME/auth.json` to the target machine/container.

### Other agents that sign in with ChatGPT

OpenCode signs in to ChatGPT with **this CLI's OAuth client** (`app_EMoamEEZ73f0CkXaXp7hrann`), the
same loopback and device-code flows, and the same `chatgpt.com/backend-api/codex/responses`
endpoint, so its tokens are interchangeable with a Codex login. Amp links ChatGPT on its own
servers and holds no OpenAI token on the device. The comparison, and what it changes for Agent
Harbor, is in
[Credential-Minting-and-Sync.md § ChatGPT Sign-In](../Credential-Minting-and-Sync.md#chatgpt-sign-in-codex-opencode-and-amp-compared).

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.codex/auth.json` (`auth_mode: chatgpt`, `tokens`). **Routing:** `HTTPS_PROXY` + `SSL_CERT_FILE`; Codex's Responses WebSocket fails through the listener (`502`) and Codex falls back to HTTPS after five reconnects (about 7 s), which is the probe's routing, not a credential effect. **Sessions:** `codex exec` (headless), the TUI, and `codex app-server` (JSON-RPC over stdio: `initialize`, `thread/start`, `turn/start`).

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/codex.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions          | native-file, 503   | native-file, 401       | native-file, next turn |
| ----------------- | ------------------ | ---------------------- | ---------------------- |
| 0.137.0 – 0.162.1 | kept A (4 retries) | no retry (turn failed) | kept A                 |

| Versions | second-session-login, 503            | second-session-login, 401                | second-session-login, next turn | programmatic, 503      | programmatic, 401      | programmatic, next turn |
| -------- | ------------------------------------ | ---------------------------------------- | ------------------------------- | ---------------------- | ---------------------- | ----------------------- |
| 0.154.0  | kept A (4 retries) (revoked a login) | no retry (turn failed) (revoked a login) | kept A (revoked a login)        | kept A (4 retries)     | no retry (turn failed) | B                       |
| 0.162.1  | kept A (4 retries) (revoked a login) | no retry (turn failed) (revoked a login) | kept A (revoked a login)        | no retry (turn failed) | no retry (turn failed) | B                       |

Measured 2026-10-26.

**What the runs show:**

- Codex never re-reads `auth.json` for a retry of a `503`.
- A `401` makes Codex reload `auth.json` only if it names the same ChatGPT account (`reload_if_account_id_matches`, `codex-rs/login/src/auth/manager.rs`); another account fails the turn: "Your access token could not be refreshed because you have since logged out or signed in to another account. Please sign in again."
- The TUI's next turn keeps the old login: Codex has no file watcher; an outside change is not observed until `reload()`.
- **Second-session login** (`codex login --device-auth`): it **revokes the previous login first** (`POST auth.openai.com/oauth/revoke` with the old account's token), then completes the device-code login; the running session keeps the old login. With real accounts the revocation kills the old account's token family for every holder.
- **Programmatic** (`account/login/start` `chatgptDeviceCode` on the session's own `app-server`): between turns the login completes, `account/updated` is sent, and the next turn carries the new account. Sent while a turn is pending, 0.162.1 fails that turn ("Fatal error: application network permission was revoked").
- **UI login:** not available; the TUI has `/logout` only.
- The Nix-built Codex 0.157.0 and later TUI exits at start ("this CLI has no complete local package") until started with `--no-daemon`, as its error says; those TUI runs record the flag in their `configuration.command`.

**Selected strategy:** Every measured version: **M6** (proxy-side substitution) in the pending turn. From the next turn **M4** where Codex is embedded through `app-server` (no Agent Harbor launch does so today), else M6.

**Needs a real test account:** Confirming that `codex login`'s revocation invalidates the previous ChatGPT login at the provider (two ChatGPT test accounts).

### Skill Files

Codex reads `SKILL.md` directories (frontmatter `name` and `description`, required; optional `agents/openai.yaml` with `interface.*`, `policy.allow_implicit_invocation` and `dependencies.tools`). Documented locations (<https://learn.chatgpt.com/docs/build-skills>, checked 2026-12-04):

| Scope  | Location                                                             |
| ------ | -------------------------------------------------------------------- |
| Repo   | `.agents/skills/` in the cwd and every parent up to the project root |
| User   | `$HOME/.agents/skills/`                                              |
| Admin  | `/etc/codex/skills/`                                                 |
| System | bundled with Codex                                                   |

Codex also still reads `$CODEX_HOME/skills/` as a **deprecated user location kept for backward compatibility**, and a trusted project's `.codex/skills/` (both measured in the Codex source, `codex-rs/ext/skills/src/host_roots.rs`, on 2026-12-04; neither is in the docs). Skills are invoked with `$skill-name` or `/skills`; `[[skills.config]]` (`path` or `name`, `enabled = false`) and `skills.bundled.enabled` disable them.

Agent Harbor delivery:

- `supports_skills()` returns `true`. The launcher writes each skill (including `--use-desktop-skill`'s `desktop-automation`) to `$CODEX_HOME/skills/<name>/SKILL.md` in the `CODEX_HOME` the session runs with. That home is session-owned in every launch that relocates it, which `$HOME/.agents/skills` is not on a host-home launch, so the deprecated location is the session-private one. If Codex drops it, the launcher must move to `$HOME/.agents/skills` for session homes and report the skill unsupported on host-home launches.
- The Extensions translator materializes a Codex skill under `.agents/skills/<name>/SKILL.md` relative to its root: the documented repo location when the root is the workspace, and the documented user location when the root is a delivery home.

## Known issues and quirks

- **Windows support is experimental**; OpenAI recommends WSL for Windows usage in official quickstart guidance.

- **Non-interactive mode is intentionally "hands-off":**
  - `codex exec` does **not** ask for command/edit approvals and defaults to a restrictive sandbox ("read-only")
  - Use `--full-auto` to allow edits, or `--sandbox danger-full-access` to allow edits + networked commands

- **Git repo requirement in `exec`:**
  - Codex requires a Git repository to avoid destructive changes
  - Override with `codex exec --skip-git-repo-check` if needed

- **Resume semantics differ by mode:**
  - `codex exec resume` preserves conversation context only; you must re-pass flags (model/sandbox/output)

- **Session file naming / IDs aren't user-controlled:**
  - No official support to manually set session IDs or rollout filenames
  - IDs are auto-generated and resume relies on the ID stored inside the JSONL

- **Sessions can be noisy across repos:**
  - `codex resume` currently shows sessions across multiple repositories
  - Issue reports propose filtering by `cwd` recorded in `session_meta`

- **Windows path quirks in session handling:**
  - A Windows issue report shows an "archive task" failure where rollout paths under `%USERPROFILE%\.codex\sessions\...` were rejected as "must be in sessions directory," hinting at path normalization edge cases

- **Login flow uses a local webserver (`localhost:1455`):**
  - On headless machines, you must copy `auth.json` or port-forward

- **Logging locations differ by mode:**
  - Interactive TUI logs to `~/.codex/log/codex-tui.log` and honors `RUST_LOG`
  - Exec mode defaults to `RUST_LOG=error` and prints inline

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). "Verified" means observed on
real traffic; "assumption" means not yet observed, to be verified by LU-M5
with the version probe and tests that `RecoveryCapability`
([Agent-Session-Supervision.md §6](../Agent-Session-Supervision.md#6-versioned-recovery-capability-contract))
records for each version range.

| Field              | Declaration                                                                                                                                                                    |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `resume`           | `codex resume <id>`; the id is the rollout's `session_meta` thread id and cannot be set by a flag (§ Session continuation). Verified in code (`session_forker.rs`).            |
| `quit`             | assumption: `/quit` at the idle prompt.                                                                                                                                        |
| `idle_prompt`      | the `›` composer line with the model line below (verified, 0.165.0, lab).                                                                                                      |
| `turn_end_report`  | the `notify` `agent-turn-complete` hook and the rollout's `task_complete` (`NativeTurnSettle`, which also tracks pending tools in code) (in code; not observed in this work).  |
| `sub_agent_report` | assumption: none.                                                                                                                                                              |
| `background_store` | assumption: background terminals are recorded in the rollout.                                                                                                                  |
| `watcher_classes`  | assumption: every command runs through the command relay, so background terminals appear as relay keepers.                                                                     |
| `rearm`            | measured on 0.165.0 in the lab: the background tail of a killed turn was gone by 45 s, and the resumed agent did not re-arm it. The app-server daemon outlives every TUI exit. |
| `resume_behavior`  | measured on 0.165.0 in the lab (mock LLM): after a checkpoint stop and after a mid-turn stop, codex resume made no request in 40 to 45 s, so it starts no turn by itself.      |
| `draft`            | assumption: read from the `›` composer on screen; no draft store known.                                                                                                        |
| `quirks`           | none recorded.                                                                                                                                                                 |
| `tested_versions`  | codex-cli 0.165.0 (resume_behavior measured in the lab).                                                                                                                       |

_Amendment (LU-M6 other agents, proposed by the LU-M6 session; awaiting
approval):_ read from the Codex source at the tags `rust-v0.165.0` and
`rust-v0.154.0` (`third-party/codex`), the `resume` and `quit` rows become:

- `resume`: the id is a UUID. Every thread id Codex writes is a UUIDv7
  (`codex-rs/protocol/src/thread_id.rs`, `ThreadId`), and `codex resume`
  takes a session id **or a session name**: a word that does not parse as a
  UUID is looked up as a name (`codex-rs/cli/src/main.rs`,
  `ResumeCommand::session_id`; `codex-rs/tui/src/lib.rs`,
  `lookup_session_target_with_app_server`). The recovery capability's Codex
  entries still accept any opaque id; narrowing them to a UUID is a change of
  the identity format, which under the migration rule refuses the recovery of
  every recorded Codex session, so it awaits a decision (recorded in
  `issues/2026-11-14-live-upgrades-of-agents-other-than-claude-need-lab-measurements-and-a-sub-agent-signal.org`).
- `quit`: `/exit` (or `/quit`, the same command,
  `codex-rs/tui/src/slash_command.rs`) at the idle prompt, measured on 0.165.0
  in the lab as typed keys (`specs/evidence/live-upgrades-lu-m5/resume-behavior.md`).
  It is **not** declared to the runner yet: the runner types the quit and its
  Enter as one write (Live-Upgrades.md § Per-agent declarations), and Codex's
  composer reads plain characters that follow each other within 8 ms as a
  paste burst, in which an Enter, and any Enter within 120 ms of the burst's
  last character, inserts a newline instead of submitting
  (`codex-rs/tui/src/bottom_pane/paste_burst.rs`, `PasteBurst::on_plain_char`,
  `PASTE_BURST_CHAR_INTERVAL`, `PASTE_ENTER_SUPPRESS_WINDOW`; `chat_composer.rs`,
  `handle_key_event_without_popup`). One write of `/exit\r` would leave
  `/exit` and a newline in the composer and Codex running. Which delivery
  works (the Enter as a later write, a bracketed paste then Enter, or the
  launcher's `tui.disable_paste_burst`) and which keys empty the composer
  (its bindings are a configurable keymap) need a lab measurement against
  the real Codex.

## Composer paste limit

The largest paste Codex's composer takes whole, as one draft that a single
Enter submits. Agent-Notification-Channel.md ANC-AREQ7's idle backstop types
a message with the events queued before it in one paste and relies on this
limit; each record names the version range, the date and the method.

_Approved 2026-12-11 by ZK (notif-routing q16)._

| Versions | Limit        | Measured | Method                                                                                                                                                         |
| -------- | ------------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| none     | not measured | —        | pending: a bracketed paste of 10, 20 and 40 KB typed by TUI injection into the real agent under the recorder, checking that the submitted prompt arrives whole |
