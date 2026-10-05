---
title: UI Introspection and Steering Broker
status: draft
last_updated: 2026-10-05
---

# UI Introspection and Steering Broker

<!-- cspell:words webview webviews neovim emacs ratatui unentitled FQDN -->

## 1. Overview & Motivation

In Agent Harbor, coding agents often execute in long-horizon, autonomous, or parallel configurations. Furthermore, agent sessions frequently run on **remote executors** (e.g. dedicated build servers, Linux virtual machines, cloud worker instances) while the developer supervises the work from a local workstation running an IDE (VS Code, Cursor, Neovim, Emacs), the WebUI in a browser, or a terminal TUI.

Agent Harbor's existing presence tracking ([`specs/Notification-Routing.md`](Notification-Routing.md)) records coarse presence channels (e.g., whether the user is reachable via Slack, WebUI, or Terminal) to route notifications to the active surface. However, supervising agents (such as Manager agents, coordinator sessions, or interactive pairing assistants) lack **deep real-time insight** into the user's immediate attention and focus:

- Which file, buffer, or document is the user currently reading or editing?
- What line number and column is their cursor on? What viewport range is displayed?
- What task, session, or branch is currently open in their editor or WebUI?
- Is the user actively typing, reviewing code, or currently idle?

Moreover, when an agent reaches a milestone, uncovers a critical defect, needs human input, or proposes a complex diff, it currently has no mechanism to **proactively guide the user's focus**. The agent must either print passive log messages or emit a notification that requires the user to manually locate the affected file, find the line, and switch workspaces.

The **UI Introspection and Steering Broker (`UI Broker`)** solves this problem by providing a secure, brokered, bidirectional bridge between agent sessions and connected client user interfaces. It enables authorized agent sessions to:

1. **Introspect User Location**: Obtain real-time, privacy-filtered telemetry on where the user currently is (active client, focused file, cursor position, active task, idle duration).
2. **Drive UI Attention Steering**: Programmatically focus specific tasks, open files at precise lines/columns, highlight code regions or diffs, and display contextual prompt cards or toasts directly within the user's active editor or WebUI.
3. **Transparent Cross-Machine Brokering**: Transparently relay introspection and steering actions when the agent session executes on a remote machine while the UI runs locally on the developer's laptop.
4. **Enforce Dynamic Permission Gating**: Govern all UI introspection and steering operations with the same defense-in-depth model used for dynamic filesystem and `sudo` access, including complete feature disablement, read-only mode, role-based pre-grants, and interactive human-in-the-loop approval.

Implementation progress is tracked in [`milestones/2026-10-05-UI-Introspection-and-Steering-Broker.milestones.org`](../milestones/2026-10-05-UI-Introspection-and-Steering-Broker.milestones.org).

---

## 2. Architecture & Remote Brokering

### High-Level Topology

```
┌────────────────────────────────────────────────────────────────────────┐
│                        User Workstation / Local Machine                │
│                                                                        │
│   ┌─────────────────────┐   ┌─────────────────┐   ┌────────────────┐   │
│   │ VS Code / Cursor    │   │  Neovim / Emacs │   │  WebUI Browser │   │
│   │ (Extension Client)  │   │  (Plugin Client)│   │  (SolidJS app) │   │
│   └──────────┬──────────┘   └────────┬────────┘   └────────┬───────┘   │
│              │                       │                     │           │
│              │ (SSE / WebSocket: telemetry & steering bus) │           │
└──────────────┼───────────────────────┼─────────────────────┼───────────┘
               ▼                       ▼                     ▼
┌────────────────────────────────────────────────────────────────────────┐
│                      Agent Harbor Server / Daemon                      │
│                                                                        │
│   ┌────────────────────────────────────────────────────────────────┐   │
│   │                      UI Introspection Broker                   │   │
│   │  - Aggregates client heartbeats into UserPresenceState         │   │
│   │  - Applies privacy sanitization (path masking, title scrub)    │   │
│   └────────────────────────────────┬───────────────────────────────┘   │
│                                    │                                   │
│   ┌────────────────────────────────┴───────────────────────────────┐   │
│   │                     UI Steering Action Broker                  │   │
│   │  - Evaluates session policy & role pre-grants                  │   │
│   │  - Dispatches interactive permission requests to Approval Bus  │   │
│   │  - Relays authorized commands to active client UI              │   │
│   └────────────────────────────────┬───────────────────────────────┘   │
└────────────────────────────────────┼───────────────────────────────────┘
                                     │ (REST API / Broker Socket)
                                     ▼
┌────────────────────────────────────────────────────────────────────────┐
│                       Remote Executor / Local Sandbox                  │
│                                                                        │
│   ┌────────────────────────────────────────────────────────────────┐   │
│   │                  Agent Session (Manager / Worker)              │   │
│   │                                                                │   │
│   │   ah agent ui presence      → Queries where user is            │   │
│   │   ah agent ui open          → Opens file & line in user editor │   │
│   │   ah agent ui focus         → Focuses task in user UI          │   │
│   │   ah agent ui notify        → Surfaces targeted toast/banner   │   │
│   └────────────────────────────────────────────────────────────────┘   │
└────────────────────────────────────────────────────────────────────────┘
```

### The Three Participants

1. **Client UI Adapters**: Running on the developer's workstation inside the active IDE (VS Code extension, Neovim/Vim plugin, Emacs package) or WebUI browser tab.
   - Pushes periodic presence telemetry (active window, focused document, cursor position, viewport, idle state) over a persistent SSE/WebSocket channel (`GET /api/v1/ui/stream`).
   - Receives inbound steering RPCs (`open_file`, `focus_task`, `highlight_range`, `show_toast`) and executes them natively using the host environment's APIs (e.g. `vscode.window.showTextDocument`, Neovim `:edit`, WebUI router navigation).
2. **Agent Harbor Server / UI Broker**: Hosted centrally within `ah-rest-server` and the daemon runtime.
   - Serves as the authoritative coordinator.
   - Maintains the consolidated `UserPresenceState` table across all connected client interfaces.
   - Enforces the policy engine: determines whether a session has rights to inspect presence or execute steering actions, verifies role pre-grants, and triggers dynamic human approvals.
   - Provides REST endpoints for sessions to query presence and dispatch actions.
3. **Agent Session & CLI**: Executing either locally or on a remote executor (`ah-executor`).
   - Interacts with the broker via typed REST endpoints or the streamlined `ah agent ui ...` CLI commands.
   - Authenticates using its task/session-scoped token (`AH_SESSION_ID` / `AH_TASK_MANAGER_DIRECT_SOCKET`).

---

## 3. Security, Privacy & Permission Gating

UI introspection and remote UI control introduce security and privacy implications if left unmanaged:

- **Introspection risk**: An unconfined agent could monitor what sensitive proprietary files or personal documents a developer is reading on their laptop.
- **Steering risk**: An erratic or prompt-injected agent could hijack the developer's editor, close open buffers, disrupt active typing, or spam intrusive popups.

To eliminate these risks, the UI Broker is built on the **exact same defense-in-depth principles as the Sudo Broker ([`specs/Sandboxing/Sudo-Broker.md`](Sandboxing/Sudo-Broker.md)) and dynamic filesystem access ([`specs/Sandboxing/Local-Sandboxing-on-Linux.md`](Sandboxing/Local-Sandboxing-on-Linux.md))**.

### Operational Modes

The UI Broker operates under four configurable modes:

| Mode          | Introspection Behavior                                       | Steering Actions Behavior                                                      | Use Case                                           |
| ------------- | ------------------------------------------------------------ | ------------------------------------------------------------------------------ | -------------------------------------------------- |
| `disabled`    | Completely disabled. Returns `presence: "disabled"` / `403`. | All steering actions rejected with `403 Forbidden` (`ui_operations_disabled`). | High-security environments; unattended CI runs.    |
| `read-only`   | Allowed (subject to path masking).                           | All steering actions rejected.                                                 | Observation-only agents; passive analytics.        |
| `dynamic`     | Allowed (subject to path masking).                           | Interactive approval required for every action not pre-approved.               | **Default mode**: interactive developer pairing.   |
| `pre-granted` | Allowed. Pre-configured actions execute without prompt.      | Explicitly listed actions permitted; unlisted actions prompt or fail closed.   | Trusted Manager agents; automated review sessions. |

### Dynamic Permission Flow & Approval Bus

When an agent requests a steering action under `mode = "dynamic"` (or when the action is not in `allowed-actions`):

1. The broker pauses the agent's request.
2. An interactive approval request is dispatched to the unified **Approval Bus** (`specs/Sandboxing/Sudo-Broker.md` § "Approval bus" & `specs/Agent-Feedback.md`).
3. A modal or notification card appears in the developer's active UI:
   ```
   [ Agent Harbor Security ]
   Agent Session 'ses-9812' (Manager) requests UI action:
   Open file 'crates/ah-cli/src/main.rs' at line 142 and highlight lines 140-155.
   [ Approve Once ]   [ Always Allow for this Session ]   [ Deny ]
   ```
4. If approved, the broker dispatches the action to the client UI and unblocks the agent's CLI/REST call with a `200 OK`. If denied or timed out (default 30 seconds), the call returns `403 Forbidden` (`permission_denied`).

### Privacy & Sanitization Filters

1. **Workspace Boundary Masking**: If the user has a file open that lives outside the Agent Harbor workspace root or active git repository, the path is masked as `<external-file>` unless `ui_broker.mask_external_paths = false`.
2. **Window Title & Tab Redaction**: Browser tab titles and non-IDE window titles are never exposed. Only recognized Agent Harbor client adapters report telemetry.
3. **Cursor & Selection Sanitization**: The broker reports line and column indices, but never exports raw uncommitted buffer text or clipboard contents.

---

## 4. Presence Introspection Schema

### `UserPresenceState`

The consolidated presence payload returned by `GET /api/v1/sessions/{id}/ui/presence`:

```jsonc
{
  "user_id": "usr_dev_zahary",
  "presence_status": "active", // "active" | "idle" | "away" | "offline"
  "idle_seconds": 12,
  "last_interaction_at": "2026-10-05T20:51:30Z",
  "active_client": {
    "client_id": "client_vscode_laptop",
    "client_type": "vscode", // "vscode" | "neovim" | "emacs" | "webui" | "tui"
    "client_version": "1.93.0",
    "hostname": "mbp-zahary.local",
    "capabilities": ["focus_task", "open_file", "highlight_range", "show_toast", "show_card"],
  },
  "focus": {
    "task_id": "tsk_auth_refactor",
    "session_id": "ses_impl_claude_1",
    "branch_id": "br_auth_refactor",
    "document": {
      "path": "crates/ah-auth/src/token.rs", // workspace-relative
      "is_dirty": true,
      "cursor": {
        "line": 84,
        "column": 19,
      },
      "viewport": {
        "start_line": 65,
        "end_line": 110,
      },
    },
  },
  "permission_tier": "dynamic", // "disabled" | "read-only" | "dynamic" | "pre-granted"
}
```

---

## 5. UI Steering Action Schema

An authorized agent dispatches an action via `POST /api/v1/sessions/{id}/ui/actions`:

### 1. `open_file`

Opens the specified file in the user's active editor, navigates the cursor to `line` and `column`, and scrolls the viewport into view.

```jsonc
{
  "action": "open_file",
  "params": {
    "file": "crates/ah-auth/src/token.rs",
    "line": 84,
    "column": 1,
    "highlight_range": {
      "start_line": 84,
      "end_line": 96,
    },
    "preview": true, // if true, opens as preview tab; does not pin buffer
  },
}
```

### 2. `focus_task`

Navigates the user's active UI (editor sidebar or WebUI) to focus a specific task, session timeline, or branch diff.

```jsonc
{
  "action": "focus_task",
  "params": {
    "task_id": "tsk_auth_refactor",
    "session_id": "ses_impl_claude_1",
    "view": "timeline", // "timeline" | "diff" | "overview" | "cards"
  },
}
```

### 3. `highlight_range`

Applies an ephemeral attention highlight in the user's active editor buffer with an optional explanatory tooltip.

```jsonc
{
  "action": "highlight_range",
  "params": {
    "file": "crates/ah-auth/src/token.rs",
    "start_line": 84,
    "end_line": 96,
    "style": "warning", // "info" | "warning" | "error" | "accent"
    "message": "Potential race condition during concurrent refresh detected by reviewer",
  },
}
```

### 4. `show_toast`

Displays a non-intrusive toast notification in the user's editor or WebUI.

```jsonc
{
  "action": "show_toast",
  "params": {
    "message": "Milestone M8 completed: 26/26 tests passing.",
    "level": "info", // "info" | "warning" | "error"
    "duration_ms": 6000,
    "action_label": "View Diff",
    "action_command": "ah session diff ses_impl_claude_1",
  },
}
```

---

## 6. REST API Endpoints

All endpoints require session or task token authentication and enforce tenant and organization isolation ([`specs/Hosted-Tenant-Isolation.md`](Hosted-Tenant-Isolation.md)).

### Endpoints Summary

| Method | Endpoint                                       | Description                                                       | Access Level   |
| ------ | ---------------------------------------------- | ----------------------------------------------------------------- | -------------- |
| `GET`  | `/api/v1/sessions/{id}/ui/presence`            | Returns the user's current presence and active focus.             | Read (Gated)   |
| `POST` | `/api/v1/sessions/{id}/ui/actions`             | Dispatches a UI steering action to the user's active client.      | Action (Gated) |
| `POST` | `/api/v1/sessions/{id}/ui/permissions/request` | Requests explicit pre-approval for an action from the user.       | Session        |
| `GET`  | `/api/v1/sessions/{id}/ui/capabilities`        | Returns supported UI actions and permission mode for the caller.  | Read           |
| `GET`  | `/api/v1/ui/stream`                            | SSE stream used by UI client adapters for telemetry and commands. | UI Client Auth |
| `POST` | `/api/v1/ui/heartbeat`                         | HTTP fallback for client presence telemetry updates.              | UI Client Auth |

---

## 7. Configuration Schema

The UI Broker is configured under the `[ui_broker]` section of `config.toml` (system, user, repository, or session level per [`specs/Configuration.md`](Configuration.md)):

```toml
[ui_broker]
# Global operational mode: "disabled", "read-only", "dynamic", "pre-granted"
mode = "dynamic"

# Roles allowed to access UI introspection and dispatch steering actions
allowed_roles = ["manager", "supervisor", "coordinator"]

# Pre-approved actions that execute without interactive prompts in dynamic mode
allowed_actions = ["focus_task", "open_file", "highlight_range", "show_toast"]

# Maximum idle duration (seconds) before reporting presence_status = "idle"
idle_threshold_seconds = 180

# Strip and mask file paths outside the current repository/workspace
mask_external_paths = true

# Strip external application and browser window titles
redact_window_titles = true

# Allow remote executors (e.g. cloud runners) to broker UI actions to local clients
allow_remote_executors = true

# Interactive approval timeout in seconds before failing closed
prompt_timeout_seconds = 30
```

---

## 8. CLI Surface Overview

The user-facing and agent-facing commands are nested under `ah agent ui ...`:

- `ah agent ui presence`: Introspect where the user currently is.
- `ah agent ui focus`: Focus a task, session, or branch in the active client.
- `ah agent ui open`: Open a file and jump to line/column in the user's editor.
- `ah agent ui highlight`: Highlight a specific line range.
- `ah agent ui notify`: Show a targeted toast or banner.
- `ah agent ui request-access`: Pre-request permission for intrusive actions.

Detailed specifications, options, and comprehensive help screens are defined in [`specs/CLI/agent-ui.md`](CLI/agent-ui.md).

---

## 9. Agent Etiquette & Best Practices

To prevent agent disruption and ensure a seamless developer experience:

1. **Never steal focus while user is typing**: If `presence.presence_status == "active"` and `presence.idle_seconds < 10`, agents SHOULD NOT invoke disruptive window-switching actions (`focus_task`). Agents SHOULD prefer non-intrusive toasts (`show_toast`) or background highlights.
2. **Batch navigation**: When guiding the user through multiple findings, do not rapidly open five files in sequence. Open the primary root cause and provide a review card linking the rest.
3. **Respect user rejections**: If a dynamic permission request is denied by the user, the agent MUST gracefully fall back to textual recommendations in the session chat and MUST NOT retry the same UI action.
