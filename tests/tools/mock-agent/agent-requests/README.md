# Agent Request Tracking

This directory contains captured API requests from third-party coding agents to track how their tool definitions change over time.

## Directory Structure

```
agent-requests/
├── {agent_name}/
│   └── {version_range}/
│       └── request.json
```

### Naming Convention

- **agent_name**: The agent type (e.g., `claude`, `codex`, `gemini`)
- **version_range**: Version range where this request format was observed (e.g., `0.4.0`, `2024.1.0`)
- **request.json**: The captured API request that triggered validation failure

## File Format

Each `request.json` file contains the agent's API request with volatile fields masked out. The following fields are **removed** before saving because they change on every request:

- `messages` — conversation content
- `metadata` — session-specific user IDs and tokens
- `max_tokens` — may vary between requests
- `stream` — streaming preference

Everything else is preserved, including:

- `tools` — tool definitions (the primary thing we track)
- `system` — system prompt (interesting to track changes)
- `model` — which model the agent uses
- `temperature` — agent's temperature setting

Files are only written when the stable content actually changes compared to the previously saved version.

## Purpose

These files serve to:

- **Track Evolution**: See how agent tool definitions change across versions
- **Debug Validation**: Understand what tools agents actually send
- **Update Profiles**: Use captured data to update tool validation profiles
- **Historical Record**: Maintain git history of agent API changes

## Capturing Requests

To capture real agent requests, set the `FORCE_TOOLS_VALIDATION_FAILURE` environment variable before running `agent-test-run.py`:

```bash
# Force all tool validation to fail to capture agent requests
export FORCE_TOOLS_VALIDATION_FAILURE=1

# Run agent-test-run.py with strict validation
python3 scripts/agent-test-run.py --agent-type claude --strict-tools-validation

# This will save real Claude requests to agent-requests/claude/{version}/request.json
```

The `FORCE_TOOLS_VALIDATION_FAILURE=1` environment variable causes the mock server to:

- Treat all tools as invalid (forcing validation failures)
- Save the complete request JSON when validation fails
- Capture the exact API requests sent by real coding agents

## Version Detection

Agent versions are resolved in priority order:

1. **User-Agent header**: Parsed from the HTTP request (e.g., `claude-cli/2.1.2 (external, cli)` → `2.1.2`)
2. **Global config**: The `--agent-version` CLI flag passed when starting the proxy
3. **Fallback**: `unknown` if neither source provides a version

## Usage

Files are automatically created when tool validation fails in strict mode (`--strict-tools-validation`) with `FORCE_TOOLS_VALIDATION_FAILURE=1` set.

To capture requests for a specific agent:

1. Set `FORCE_TOOLS_VALIDATION_FAILURE=1` in your environment
2. Run `agent-test-run.py --agent-type {agent} --strict-tools-validation`
3. The agent will make requests that fail validation
4. Real API requests are saved to `agent-requests/{agent}/{version}/request.json`
5. Commit the files to git to track agent API evolution
