# AntiGravity CLI (agy) — Integration Notes

## Overview

- Website: https://antigravity.google.com
- Documentation: https://antigravity.google.com/docs
- Source/GitHub: Internal / Google Deepmind
- Version tested: 1.0.0
- Short description: AntiGravity CLI (`agy`) is an advanced agentic coding tool capable of complex autonomous task execution, terminal manipulation, file editing, and sub-agent coordination.

### Task start-up commands

Canonical invocations for starting tasks with `agy`:

- Direct prompt on the CLI:
  ```bash
  agy --prompt "Fix the bug in main.rs"
  ```
- Non-interactive mode:
  ```bash
  agy --non-interactive --prompt "Run tests and refactor module"
  ```
- Machine-readable output (JSON / stream-json):
  ```bash
  agy --output-format json --prompt "Analyze codebase"
  ```
- Session continuation:
  ```bash
  agy --resume <session-id> --prompt "Continue task"
  ```
- Specifying model:
  ```bash
  agy --model gemini-3.5-pro --prompt "Implement feature"
  ```

### Support for custom hooks

`agy` supports step execution hooks configured in `.agy/hooks.json` or via `--hook-cmd`. These hooks execute before and after tool calls, allowing Agent Harbor to trigger point-in-time snapshots for time-travel functionality.

### How to skip initial onboarding screens on first launch

Set environment variables to bypass interactive onboarding, telemetry prompts, and authentication dialogs:
```bash
export AGY_NON_INTERACTIVE=1
export AGY_SKIP_ONBOARDING=1
export AGY_TELEMETRY_ENABLED=0
```

### Checkpointing (point-in-time restore of chat + filesystem)

- Official checkpointing: Supported via `agy checkpoint save <id>` and `agy checkpoint restore <id>`.
- Scope: Covers both conversation transcript state and workspace filesystem state.
- Restore semantics: Restores git working tree state and internal turn conversation history to the designated checkpoint turn.

### Session continuation (conversation resume)

- Resume command: `agy --resume <session-id>`
- Persisted context: Conversation transcript, tool call history, and environment metadata.

### Where are chat sessions stored?

- Linux: `~/.config/agy/sessions/`
- macOS: `~/Library/Application Support/agy/sessions/`
- Windows: `%APPDATA%\agy\sessions\`

### What is the format of the persistent chat sessions?

Chat sessions are stored as JSON files (`<session-id>.json`) containing structured turns, messages, thoughts, and tool call invocations.

### How to run the agent with a set of MCP servers?

Configure MCP servers via `--mcp-config` or environment variable `AGY_MCP_CONFIG`:
```bash
agy --mcp-config ./mcp-servers.json --prompt "Build project"
```

### Credentials

Credentials are stored in `~/.config/agy/credentials.json` or provided via environment variable `AGY_API_KEY`.

### Agent Harbor Output Options Mapping

| AH Option           | Values                                                | Description                                   |
| ------------------- | ----------------------------------------------------- | --------------------------------------------- |
| `--output-format`   | `text` (default), `basic-text`, `json`, `stream-json` | Output format and TUI style                   |
| `--output-flavor`   | `native` (default), `ah`                              | Output schema (native vs normalized)          |
| `--non-interactive` | flag                                                  | Exit after first turn (single-shot execution) |

**Mapping Table:**

| AH Options                    | Agent Native Option             | Notes                                       |
| ----------------------------- | ------------------------------- | ------------------------------------------- |
| `--output-format=text`        | (default)                       | Full rich TUI with dynamic animation        |
| `--output-format=basic-text`  | `--basic`                       | Line-by-line plaintext output               |
| `--output-format=json`        | `--output-format json`          | Structured JSON summary on completion       |
| `--output-format=stream-json` | `--output-format stream-json`   | Streaming JSON events line-by-line          |
| `--non-interactive`           | `--non-interactive`             | Exits after single execution turn           |

### PoC Experimentation with LLM API Proxy

- Headless non-interactive launch: `agy -p "prompt"` or `agy --non-interactive --prompt "prompt"`
- Base URL Override: `AGY_API_BASE_URL` or `--api-base-url`
- Proxy Environment Variables: `AGY_API_BASE_URL`, `AGY_API_KEY`
- Synthetic HOME setup: Pre-seed `~/.antigravity/auth.json` and `~/.antigravity/config.toml` with `permission_mode = "always-approve"`.

### Session File Format & Event Correlation

- Sessions Location: `~/.antigravity/sessions/<session-id>/`
- Transcript file: `transcript.jsonl` containing JSON line records:
  - `{"type": "user", "content": "..."}`
  - `{"type": "assistant", "content": "...", "tool_calls": [{"id": "call_123", "name": "edit_file", "args": {...}}]}`
  - `{"type": "tool_result", "tool_use_id": "call_123", "output": "..."}`
- Tool Call Correlation: `tool_use_id` maps directly to `EventFusionBuffer` events for multi-source event fusion.
- Resume semantics: `agy --conversation <session-id>` or `agy --continue` (`-c`).

### Known issues and quirks

- Requires valid `AGY_API_KEY` or LLM Proxy interceptor when running in non-interactive CI environments.

