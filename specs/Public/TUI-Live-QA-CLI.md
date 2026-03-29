---
title: TUI Live QA CLI Surface
status: draft
last_updated: 2026-03-24
---

# TUI Live QA CLI Surface

This document defines the proposed CLI and control-socket surface for driving a
live Agent Harbor dashboard in automated QA runs.

The harness must support both launching a fresh named dashboard and attaching
to an existing running dashboard instance. The CLI provides stable,
machine-readable primitives for:

- inspecting dashboard state
- sending keyboard input
- sending mouse clicks
- capturing dashboard and agent panes
- waiting for task/session lifecycle milestones

## Design Goals

- Prefer semantic `ah` commands over raw tmux scripting where possible.
- Keep all automation commands JSON-clean when `--json` is enabled.
- Reuse the existing `ah tui` and control-socket architecture rather than
  introducing a separate automation binary first.
- Make the primary verification path work with authenticated live agents, not
  only mock sessions, so capture and inspection operate against real agent
  panes.
- Keep attached and non-attached runs semantically equivalent from the scenario
  definition point of view.
- Preserve enough metadata to let a non-attached run become manually attached
  later without losing observability.
- Surface raw underlying error details whenever automation or workspace
  preparation fails, rather than only a downstream dashboard symptom.
- Support both:
  - low-level coordinate actions
  - higher-level stable target IDs discovered via `ah tui inspect`

## Compatibility With Current CLI

- `ah tui send-keys --session-id <SESSION_ID>` already exists and should remain
  valid.
- The wave-1 change is to extend that command with dashboard-aware targets
  rather than replace it.
- The other commands in this document are proposed additions on top of the
  existing `task.list`, `task.create`, `task.stop`, `session.list`,
  `session.status`, `session.inject_input`, and `tui.refresh` surface.

## Dashboard Resolution

All live-QA `ah tui` automation commands resolve the target dashboard in this
order:

1. `--dashboard-socket <PATH>`
2. `--name <NAME>`
3. default dashboard instance

When `--dashboard-socket` is given, the command talks directly to that socket.
When `--name` is given, the command derives the correct control socket and tmux
instance for that named dashboard. If neither is given, the default dashboard
instance is used.

## Stable Target IDs

`ah tui inspect --json` should expose stable target IDs for currently visible
interactive elements. Wave-1 target IDs should include:

- `draft-action:new-task`
- `draft-action:repository`
- `draft-action:branch`
- `draft-action:agent`
- `draft-action:advanced`
- `draft-action:go`
- `task-card:<task_id>`
- `task-action:<task_id>:open`
- `task-action:<task_id>:info`
- `task-action:<task_id>:stop`
- `task-action:<task_id>:clear`
- `task-action:<task_id>:keep-left`
- `task-action:<task_id>:keep-right`
- `modal-input:<modal_kind>`
- `modal-button:<modal_kind>:accept`
- `modal-button:<modal_kind>:cancel`
- `modal-option:<modal_kind>:<index>`

The runner should prefer `target_id` over hard-coded coordinates whenever a
visible target ID is available.

## Commands

### `ah tui inspect`

```text
ah tui inspect [OPTIONS]
```

DESCRIPTION

Returns the current live-dashboard state, including focus, visible cards,
visible modal, live session mappings, and visible click targets.

OPTIONS

- `--dashboard-socket <PATH>`: Connect to a specific dashboard control socket.
- `--name <NAME>`: Resolve a named dashboard instance.
- `--scope <summary|targets|capture|all>`: Select output detail level. Default:
  `summary`.
- `--json`: Emit machine-readable JSON.

JSON OUTPUT

```json
{
  "attached": true,
  "instance": "default",
  "route": "control_socket",
  "control_socket": "/tmp/agent-harbor/tui-control.sock",
  "tmux": {
    "socket_name": "agent-harbor",
    "session_name": "ah",
    "window_index": 0,
    "pane_id": "%1"
  },
  "dashboard": {
    "focus": {
      "kind": "task_card",
      "task_id": "task-123"
    },
    "active_modal": null,
    "visible_tasks": [
      {
        "task_id": "task-123",
        "title": "Reply with live qa ready",
        "status": "running",
        "repository": "agent-harbor-2",
        "branch": "live-qa-lq001"
      }
    ],
    "visible_sessions": [
      {
        "session_id": "sess-123",
        "task_id": "task-123",
        "status": "running"
      }
    ],
    "targets": [
      {
        "id": "task-action:task-123:open",
        "kind": "task_action",
        "task_id": "task-123",
        "action": "open",
        "col": 55,
        "row": 15
      }
    ]
  }
}
```

### `ah tui send-keys`

```text
ah tui send-keys [OPTIONS] [KEYS...]
```

DESCRIPTION

Sends keyboard input to a live dashboard target. This extends the existing
session-oriented command with dashboard-aware targets.

TARGET SELECTION

- `--session-id <SESSION_ID>`: Send input to a specific agent session PTY.
- `--target dashboard`: Send input to the dashboard pane.
- `--target active`: Send input to the currently focused pane/window within the
  target dashboard instance.

Exactly one of `--session-id` or `--target` must be provided.

OPTIONS

- `--dashboard-socket <PATH>`
- `--name <NAME>`
- `--session-id <SESSION_ID>`
- `--target <dashboard|active>`
- `--literal <TEXT>`: Send literal text instead of symbolic key tokens.
- `--json`

SYMBOLIC KEYS

Wave-1 support should include:

- `Tab`, `BackTab`, `Enter`, `Esc`
- `Up`, `Down`, `Left`, `Right`
- `PageUp`, `PageDown`, `Home`, `End`
- `F1` through `F12`
- `C-c`, `C-d`, `C-j`, `C-k`

JSON OUTPUT

```json
{
  "sent": true,
  "route": "control_socket",
  "target": "active",
  "keys": ["F1"]
}
```

### `ah tui click`

```text
ah tui click [OPTIONS]
```

DESCRIPTION

Sends a mouse click to a live dashboard target. Prefer `--target-id` when the
element is present in `ah tui inspect --json`.

TARGET SELECTION

- `--target dashboard`
- `--target active`
- `--session-id <SESSION_ID>`

Exactly one target selector must be provided.

CLICK ADDRESSING

- `--target-id <ID>`: Resolve coordinates from `ah tui inspect --json`
  target metadata. Valid only for dashboard-target clicks.
- `--col <N> --row <N>`: Click explicit 1-based terminal coordinates.

OPTIONS

- `--dashboard-socket <PATH>`
- `--name <NAME>`
- `--target <dashboard|active>`
- `--session-id <SESSION_ID>`
- `--target-id <ID>`
- `--col <N>`
- `--row <N>`
- `--button <left|right|middle>`: Default `left`.
- `--count <1|2>`: Default `1`.
- `--json`

JSON OUTPUT

```json
{
  "clicked": true,
  "route": "control_socket",
  "target": "dashboard",
  "target_id": "task-action:task-123:open",
  "resolved": {
    "col": 55,
    "row": 15,
    "button": "left",
    "count": 1
  }
}
```

### `ah tui capture`

```text
ah tui capture [OPTIONS]
```

DESCRIPTION

Captures the current contents of the dashboard pane, the active pane, or a
specific session pane.

TARGET SELECTION

- `--target dashboard`
- `--target active`
- `--target session --session-id <SESSION_ID>`

OPTIONS

- `--dashboard-socket <PATH>`
- `--name <NAME>`
- `--target <dashboard|active|session>`
- `--session-id <SESSION_ID>`: Required when `--target session`.
- `--format <plain|ansi|json>`: Default `plain`.
- `--output <PATH>`: Write the capture body to a file.
- `--json`

OUTPUT RULES

- Without `--output`:
  - `--format plain|ansi` prints the capture body to stdout unless `--json` is used.
  - `--format json --json` emits a structured capture object.
- With `--output --json`:
  - write capture body to the requested file
  - stdout emits only metadata and file path

JSON OUTPUT

```json
{
  "captured": true,
  "route": "control_socket",
  "target": "dashboard",
  "format": "plain",
  "output_path": "logs/tui-live-qa-20260324/LQ-001/dashboard_step1.txt",
  "line_count": 43,
  "sha256": "..."
}
```

For `--format json`, the body should include normalized render content plus
cursor/focus metadata suitable for assertions.

### `ah task wait`

```text
ah task wait <TASK_ID> [OPTIONS]
```

DESCRIPTION

Polls task state until the requested status (or one of several statuses) is
observed or a timeout expires.

OPTIONS

- `--for-status <STATUS>`: Repeatable.
- `--timeout-secs <N>`: Default `45`.
- `--poll-ms <N>`: Default `250`.
- `--json`

JSON OUTPUT

```json
{
  "matched": true,
  "task_id": "task-123",
  "status": "completed",
  "elapsed_ms": 18220
}
```

### `ah session wait`

```text
ah session wait <SESSION_ID> [OPTIONS]
```

DESCRIPTION

Polls session state until the requested status (or one of several statuses) is
observed or a timeout expires.

OPTIONS

- `--for-status <STATUS>`: Repeatable.
- `--timeout-secs <N>`: Default `45`.
- `--poll-ms <N>`: Default `250`.
- `--json`

JSON OUTPUT

```json
{
  "matched": true,
  "session_id": "sess-123",
  "status": "idle",
  "elapsed_ms": 9210
}
```

## Control-Socket Methods

The live-QA commands above map to control-socket methods as follows:

- `ah tui inspect` -> `tui.inspect`
- `ah tui send-keys --target ...` -> `tui.input`
- `ah tui click ...` -> `tui.click`
- `ah tui capture ...` -> `tui.capture`

For backward compatibility, session-scoped input may continue to accept
`session.inject_input` internally, but new automation should target
`tui.input` so dashboard, active-pane, and session input share one model.

Proposed request shapes:

### `tui.inspect`

```json
{
  "id": 1,
  "method": "tui.inspect",
  "params": {
    "scope": "all"
  }
}
```

### `tui.input`

```json
{
  "id": 2,
  "method": "tui.input",
  "params": {
    "target": "active",
    "keys": ["F1"]
  }
}
```

### `tui.click`

```json
{
  "id": 3,
  "method": "tui.click",
  "params": {
    "target": "dashboard",
    "target_id": "task-action:task-123:open",
    "button": "left",
    "count": 1
  }
}
```

### `tui.capture`

```json
{
  "id": 4,
  "method": "tui.capture",
  "params": {
    "target": {
      "kind": "session",
      "session_id": "sess-123"
    },
    "format": "ansi"
  }
}
```

## Wave-1 Non-Goals

- Pixel-diff image capture
- Full semantic automation for every modal workflow
- Replacing all tmux fallback logic immediately
- A monolithic `ah qa` entrypoint before the lower-level primitives settle
