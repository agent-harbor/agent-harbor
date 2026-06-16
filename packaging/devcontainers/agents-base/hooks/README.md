# Agent Harbor Hook Bridges (SC25 C4a)

The `agent-harbor-agents-base` image ships per-agent hook scripts at
the canonical lifecycle paths each agent runtime discovers
automatically:

- `~/.claude/hooks/{on-tool-use,on-message,on-thinking}` (Claude Code)
- `~/.codex/hooks/{on-tool-use,on-message,on-thinking}` (OpenAI Codex CLI)
- `~/.config/codex/hooks/` (legacy; kept for in-image discoverability)
- `~/.config/gemini-cli/hooks/`, `~/.config/cursor-cli/hooks/`,
  `~/.config/opencode/hooks/`, `~/.config/aider/hooks/` (placeholders
  ready for project hook authors)

Each script is a thin shell wrapper around
`~/.local/bin/ah-emit-session-moment`, which:

1. POSTs a `SessionMoment` JSON object to the in-VM recorder's UDS
   at `$AH_RECORDER_SOCKET` (defaults to
   `/run/ah-recorder/session.sock`). Transports tried in order:
   curl, socat, python3, nc.
2. Mirrors the same JSON line to `$AH_SESSION_MOMENT_LOG` (defaults
   to `/tmp/ah-session-moments.jsonl`) — the SessionFileEvent
   watcher source per `specs/Public/AHR-Event-Fusion.md §Design`
   step 4.
3. Exits 0 unconditionally so a misconfigured hook never breaks the
   agent's command pipeline.

## How agents discover these hooks

### Claude Code

`~/.claude/settings.json`:

```json
{
  "hooks": {
    "PostToolUse": "~/.claude/hooks/on-tool-use",
    "UserPromptSubmit": "~/.claude/hooks/on-message",
    "Thinking": "~/.claude/hooks/on-thinking"
  }
}
```

### Codex

`~/.codex/config.yaml` (Codex 0.10+) or `~/.config/codex/config.yaml`
(legacy):

```yaml
hooks:
  post_tool_use: ~/.codex/hooks/on-tool-use
  on_message: ~/.codex/hooks/on-message
  on_thinking: ~/.codex/hooks/on-thinking
```

## Customizing the payload

The wrapper scripts forward agent-supplied env vars (`TOOL_NAME`,
`TOOL_USE_ID`, `MESSAGE_ROLE`, etc.) into
`ah-emit-session-moment` as `--label` / `--description` / `--tool`
flags. Projects that want richer payloads can replace any wrapper
in-place; the image installs them under `$HOME` so they're writable.

The helper accepts:

```
ah-emit-session-moment --kind <kind> --tool <name> \
                       --label <label> --description <text> \
                       --details <free-form>
```

Unknown flags are silently ignored so future agent versions can
extend the env contract without breaking older images.
