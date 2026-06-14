# Agent Harbor Hook Stubs (SC11)

This directory ships in the SC11 Layer-2.5 `agent-harbor-agents-base`
image at the per-agent canonical hook locations:

- `~/.claude/hooks/` (Claude Code)
- `~/.config/codex/hooks/` (OpenAI Codex CLI)
- `~/.config/gemini-cli/hooks/` (Gemini CLI)
- `~/.config/cursor-cli/hooks/` (Cursor CLI)
- `~/.config/opencode/hooks/` (OpenCode)
- `~/.config/aider/hooks/` (Aider)

## What this is

A **stub** scaffolding per
`specs/Public/Nix-Devcontainer/Devcontainer-Design.md §"Time-Travel
Event Emission in Devcontainer"`. The real implementation wires
agent-provided hooks (`PreToolUse`, `PostToolUse`, etc.) to the
SessionMoment / FsSnapshot pipeline once the AHR fusion infrastructure
migrates from the recorder
(`specs/Public/AHR-Event-Fusion.md`).

## What's available now

A helper script at `~/.local/bin/ah-emit-session-moment` that accepts
`--kind <name> --tool <name> --details <text>` and writes a JSON line
to `${AH_SESSION_MOMENT_LOG:-/tmp/ah-session-moments.jsonl}`. Projects
can drop a hook configuration that invokes this helper to verify the
in-container hook wiring before the AHR fusion lands.

## How to use it today

For Claude Code, add to `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PostToolUse": "~/.local/bin/ah-emit-session-moment --kind tool-end --tool ${TOOL_NAME}"
  }
}
```

For Codex, add to `~/.config/codex/config.yaml`:

```yaml
hooks:
  post_tool_use: ~/.local/bin/ah-emit-session-moment --kind tool-end --tool ${TOOL}
```

The stub helper accepts whatever flags the agent's templating
produces and silently ignores unknown arguments, so a misconfigured
hook string can't break the agent's command pipeline.
