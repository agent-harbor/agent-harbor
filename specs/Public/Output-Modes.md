---
title: Agent Output Modes
status: Stable
last_updated: 2026-05-12
---

# Agent Output Modes

This spec is the single source of truth for the **output configuration** that Agent Harbor accepts whenever an agent is launched — both via the [CLI](CLI.md) (`ah agent start`, `ah task new`, …) and via the [REST API](REST-Service/API.md) (`POST /api/v1/tasks`). Both surfaces accept the same set of options, just spelled differently (CLI flags vs JSON fields). This document defines the option names, their semantics, and the defaults; the CLI and REST specs reference this document and only enumerate which option names they accept so the encoding stays in sync.

## Options

Three orthogonal options control how an agent emits its output and how long it stays interactive:

| Concept           | CLI flag                 | REST field              | Type                                                      |
| ----------------- | ------------------------ | ----------------------- | --------------------------------------------------------- |
| Output **format** | `--output-format <VAL>`  | `output.format`         | `"text"` \| `"basic-text"` \| `"json"` \| `"stream-json"` |
| Output **flavor** | `--agent-ui-style <VAL>` | `output.flavor`         | `"native"` \| `"ah"`                                      |
| Interactivity     | `--non-interactive`      | `output.nonInteractive` | bool                                                      |

### `format` — output serialization and TUI style

Controls how the agent renders its work to the terminal/log/stream:

- **`"text"`** (default): Full animated TUI with cursor positioning, live updates, progress bars, and screen redraws. Best for human-driven interactive sessions.
- **`"basic-text"`**: Line-by-line stdout appending without cursor movement or animations. The screen is not redrawn; each new event prints as a new line. Suitable for piping into log collectors, CI captures, or terminals without ANSI support.
- **`"json"`**: A single JSON object emitted at task completion. Useful for one-shot scripted use where only the final result is needed.
- **`"stream-json"`**: Newline-delimited JSON events streamed in real time as the agent produces them. Each line is one event matching the agent's chosen output `flavor`. Suitable for downstream tools that want event-level granularity without scraping a TUI.

CLI shortcut: passing the global `--json` flag implies `--output-format=json`.

### `flavor` — output schema

Controls _which_ schema the events conform to:

- **`"native"`** (default): The agent emits its own native output schema. For example, Claude Code emits Anthropic-style events; Codex emits OpenAI-style; OpenCode/Goose emit their own. Consumers that want vendor-specific behaviour pick this.
- **`"ah"`**: Output is normalized to Agent Harbor's unified schema. For ACP-capable agents this enables the Agent Activity TUI with structured display of thoughts, tool calls, and file edits. Tools and the WebUI rely on this flavor for cross-agent consistency. CLI accepts aliases `"agent-harbor"` and `"agent harbor"` (case-insensitive) for the same value.

### `nonInteractive` — single-turn execution

- **`false`** (default): The agent remains running after producing its first turn so it can receive follow-up prompts via ACP, the WebUI Instructions Card, or `POST /api/v1/sessions/{id}/prompt`.
- **`true`**: Agent Harbor exits when the agent's first turn ends. Equivalent to `claude -p`, `codex exec`, `cursor-agent -p`, etc. Required for the CLI `--prompt` shortcut.

CLI shortcut: the global `--non-interactive` flag enables this.

## Strict mode

When the requested combination is not natively supported by the chosen agent (for example, asking for `flavor: "ah"` from an agent without an ACP implementation), the launcher tries to fall back to the closest natively-supported combination and prints a warning. Callers that want to fail loudly instead can pass `--strict-output-spec` (CLI) or `"output.strict": true` (REST) — the launcher returns a non-zero exit code / `400 Bad Request` if the exact combination cannot be honoured.

## Cross-References

- [CLI.md §ah agent start](CLI.md) — the CLI flag surface that accepts these options.
- [REST-Service/API.md §Create Task / Session](REST-Service/API.md#create-task--session) — the REST request body that accepts these options.
- [TUI-PRD.md](TUI-PRD.md) — describes the rendered output when `format: "text"` is chosen with `flavor: "ah"` (the Agent Activity TUI).
