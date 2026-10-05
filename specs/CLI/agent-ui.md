# AH CLI: UI Introspection and Steering (`ah agent ui`)

[← Back to CLI Overview](README.md)

---

The `ah agent ui` command family allows agent sessions (especially Manager and Coordinator agents) to introspect where the human developer is currently working and guide their attention by driving actions in their active editor or WebUI.

Domain specification: [UI-Introspection-and-Steering-Broker](../UI-Introspection-and-Steering-Broker.md).

All commands automatically detect the active session context via `AH_SESSION_ID` or task tokens, authenticate against the Agent Harbor daemon/server, and honor the configured security mode (`disabled`, `read-only`, `dynamic`, `pre-granted`).

---

## Command Group: `ah agent ui`

```text
ah agent ui <COMMAND>

COMMANDS:
  presence        Introspect where the user currently is (active client, focused file, cursor, idle state)
  focus           Focus a specific task, session, or branch in the user's active UI
  open            Open a file and position the cursor at a line/column in the user's editor
  highlight       Highlight a range of lines in the user's active editor with an optional message
  notify          Display a targeted notification toast or banner in the user's active UI
  request-access  Request pre-approval for dynamic UI steering permissions from the user
  help            Print detailed help for a subcommand
```

---

## 1. `ah agent ui presence`

### Synopsis

```sh
ah agent ui presence [OPTIONS]
```

### DESCRIPTION

Introspects the real-time presence and attention focus of the user. Returns information about the active client (VS Code, Neovim, Emacs, WebUI, TUI), the currently focused document and cursor coordinates, the active task or branch, and idle duration. File paths outside the workspace are masked unless privacy overrides are permitted.

### OPTIONS

| Flag                | Type   | Default          | Description                                     |
| :------------------ | :----- | :--------------- | :---------------------------------------------- |
| `--json`            | flag   | `false`          | Output presence telemetry as structured JSON    |
| `--session <ID>`    | string | `$AH_SESSION_ID` | Session ID making the inquiry                   |
| `--wait-for-active` | flag   | `false`          | Block until the user returns from idle state    |
| `--timeout <SECS>`  | u64    | `30`             | Timeout in seconds when waiting for active user |

### Examples

```sh
# Human-readable presence overview
ah agent ui presence

# Machine-readable output for programmatic agent decisions
ah agent ui presence --json

# Wait until the user is actively interacting before triggering attention actions
ah agent ui presence --wait-for-active --timeout 60
```

### Sample Output (`--json`)

```json
{
  "presence_status": "active",
  "idle_seconds": 4,
  "active_client": {
    "client_type": "vscode",
    "hostname": "workstation-mac",
    "capabilities": ["open_file", "focus_task", "highlight_range", "show_toast"]
  },
  "focus": {
    "task_id": "task-auth-impl",
    "session_id": "ses-impl-1",
    "document": {
      "path": "crates/ah-auth/src/lib.rs",
      "cursor": { "line": 42, "column": 10 },
      "viewport": { "start_line": 20, "end_line": 65 }
    }
  }
}
```

---

## 2. `ah agent ui focus`

### Synopsis

```sh
ah agent ui focus [OPTIONS]
```

### DESCRIPTION

Guides the user's active interface to focus on a specific task, session timeline, or branch view. In an editor extension, this expands the task accordion and focuses the timeline. In the WebUI, it routes the browser to the task details page.

### OPTIONS

| Flag             | Type   | Default    | Description                                                 |
| :--------------- | :----- | :--------- | :---------------------------------------------------------- |
| `--task <ID>`    | string | (none)     | Task ID to focus in the UI                                  |
| `--session <ID>` | string | (none)     | Session ID whose activity stream should be focused          |
| `--branch <ID>`  | string | (none)     | Branch ID to display in the diff/workspace explorer         |
| `--view <VIEW>`  | string | `timeline` | Sub-view to focus (`timeline`, `diff`, `overview`, `cards`) |
| `--json`         | flag   | `false`    | Output execution result as JSON                             |

### Examples

```sh
# Focus a task's activity timeline in the user's editor sidebar
ah agent ui focus --task task-refactor-api

# Focus a specific sub-agent session and show its diff view
ah agent ui focus --session ses-review-security --view diff
```

---

## 3. `ah agent ui open`

### Synopsis

```sh
ah agent ui open [OPTIONS] <FILE>
```

### DESCRIPTION

Instructs the user's active editor to open the specified file, move the cursor to the target line and column, and bring the viewport into view. In dynamic mode, this action may trigger an interactive approval prompt on the user's approval bus.

### ARGUMENTS

- `<FILE>`: Path to the file to open (workspace-relative or absolute). Must reside within the allowed repository/workspace boundary.

### OPTIONS

| Flag                      | Type   | Default | Description                                            |
| :------------------------ | :----- | :------ | :----------------------------------------------------- |
| `-l, --line <N>`          | u32    | `1`     | Line number to navigate to (1-indexed)                 |
| `-c, --col <N>`           | u32    | `1`     | Column number to navigate to (1-indexed)               |
| `--highlight <START-END>` | string | (none)  | Highlight range to apply, e.g. `45-58`                 |
| `--preview`               | flag   | `true`  | Open as a preview tab (does not pin buffer in VS Code) |
| `--json`                  | flag   | `false` | Output execution result as JSON                        |

### Examples

```sh
# Open a file at line 84
ah agent ui open crates/ah-core/src/session.rs --line 84

# Open a file and highlight an entire function body
ah agent ui open src/auth.rs --line 120 --highlight 120-145
```

---

## 4. `ah agent ui highlight`

### Synopsis

```sh
ah agent ui highlight [OPTIONS] <FILE>
```

### DESCRIPTION

Applies an ephemeral attention highlight over a range of lines in the user's active editor, optionally attaching an explanatory hover message or banner. Useful for pointing out code review findings, compile errors, or security vulnerabilities without moving the user's cursor.

### ARGUMENTS

- `<FILE>`: Target file path within the workspace.

### OPTIONS

| Flag                      | Type   | Default    | Description                                                          |
| :------------------------ | :----- | :--------- | :------------------------------------------------------------------- |
| `-r, --range <START-END>` | string | (required) | Line range to highlight, formatted as `<start>-<end>` (e.g. `12-25`) |
| `-m, --message <TEXT>`    | string | (none)     | Tooltip or gutter annotation message                                 |
| `-s, --style <STYLE>`     | string | `warning`  | Visual highlight style (`info`, `warning`, `error`, `accent`)        |
| `--clear`                 | flag   | `false`    | Clear existing agent highlights in the file                          |
| `--json`                  | flag   | `false`    | Output execution result as JSON                                      |

### Examples

```sh
# Highlight lines with a warning message
ah agent ui highlight src/parser.rs --range 45-52 --style warning \
  --message "Unbounded recursion detected in grammar rule"

# Clear existing highlights in the file
ah agent ui highlight src/parser.rs --clear
```

---

## 5. `ah agent ui notify`

### Synopsis

```sh
ah agent ui notify [OPTIONS] <MESSAGE>
```

### DESCRIPTION

Surfaces a non-intrusive notification toast or status bar banner in the user's active UI. Can optionally include an interactive action button that executes a follow-up command or opens a URL/diff when clicked.

### ARGUMENTS

- `<MESSAGE>`: Notification text to display to the user.

### OPTIONS

| Flag                     | Type   | Default | Description                                               |
| :----------------------- | :----- | :------ | :-------------------------------------------------------- |
| `-l, --level <LEVEL>`    | string | `info`  | Urgency level (`info`, `warn`, `urgent`)                  |
| `--duration <MS>`        | u64    | `5000`  | Toast display duration in milliseconds (0 for persistent) |
| `--action-label <LABEL>` | string | (none)  | Label for clickable action button (e.g. "Review Diff")    |
| `--action-cmd <CMD>`     | string | (none)  | Command or URL to trigger on action click                 |
| `--json`                 | flag   | `false` | Output execution result as JSON                           |

### Examples

```sh
# Display a brief completion toast
ah agent ui notify "Test suite passed: 142/142 tests green"

# Display an urgent warning with an action button
ah agent ui notify "Migration failed on local schema" --level urgent \
  --action-label "View Logs" --action-cmd "ah session logs ses-4912 --tail 50"
```

---

## 6. `ah agent ui request-access`

### Synopsis

```sh
ah agent ui request-access [OPTIONS]
```

### DESCRIPTION

Explicitly requests pre-approval from the human developer for UI steering actions before executing them. Prompts the user on the Approval Bus with the provided justification. Once approved, subsequent matching UI actions run without interrupting the user.

### OPTIONS

| Flag                         | Type   | Default | Description                                                           |
| :--------------------------- | :----- | :------ | :-------------------------------------------------------------------- |
| `-a, --action <ACTION>`      | string | `all`   | Action to pre-approve (`open_file`, `focus_task`, `highlight`, `all`) |
| `-j, --justification <TEXT>` | string | (none)  | Explanation shown to the user in the approval prompt                  |
| `--timeout <SECS>`           | u64    | `30`    | Timeout to wait for user decision                                     |
| `--json`                     | flag   | `false` | Output decision result as JSON                                        |

### Examples

```sh
# Request permission to guide user through code review findings
ah agent ui request-access --action open_file \
  --justification "Allow Manager to navigate editor to files needing human review"
```
