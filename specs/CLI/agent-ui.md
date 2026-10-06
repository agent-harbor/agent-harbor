# AH CLI: UI Introspection and Code-Anchored Steering (`ah agent ui`)

[← Back to CLI Overview](README.md)

---

The `ah agent ui` command family allows agent sessions (especially Manager and Coordinator agents) to introspect where the human developer is currently working, non-intrusively reveal files and diffs, and anchor interactive comment/question threads directly to code ranges in the user's active editor or WebUI.

Domain specification: [UI-Introspection-and-Steering-Broker](../UI-Introspection-and-Steering-Broker.md).

All commands automatically detect the active session context via `AH_SESSION_ID` or task tokens, authenticate against the Agent Harbor daemon/server, and honor the configured security mode (`disabled`, `read-only`, `dynamic`, `pre-granted`).

> [!IMPORTANT]
> **First-Principles Constraints**:
>
> - **Focus manipulation is disallowed**: Commands never steal active keyboard focus or switch active editor tabs while the user is typing.
> - **Status line writes are disallowed**: Top-bar progress indicators and session summaries are structurally managed by milestone executive summaries, proxy-intercepted agent recaps, or custom SolidJS indicator components authored in `--loop=program` (which mount into designated top-bar and popup slots). Agents cannot arbitrarily overwrite the status line with raw strings.

---

## Command Group: `ah agent ui`

```text
ah agent ui <COMMAND>

COMMANDS:
  presence      Introspect where the user currently is (active client, focused file, cursor, idle state)
  reveal        Open a file in preview or side-by-side split without stealing active typing focus
  diff          Open a first-class side-by-side or inline diff comparison in the user's UI
  comment       Attach an interactive question or review thread anchored to a file/diff line range
  notify        Display a non-modal notification toast or banner in the user's active UI
  help          Print detailed help for a subcommand
```

Companion command group: [`ah agent question`](#companion-command-ah-agent-question) for managing interactive question threads and retrieving question details by ID.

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

# Wait until the user is actively interacting before triggering review actions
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
    "capabilities": ["reveal_file", "open_diff", "comment_thread", "notify"]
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

## 2. `ah agent ui reveal`

### Synopsis

```sh
ah agent ui reveal [OPTIONS] <FILE>
```

### DESCRIPTION

Opens `<FILE>` in the user's active editor at the specified line and column. To preserve the developer's focus and typing flow, the file is opened **non-intrusively** (as a preview tab or in an adjacent side-by-side editor split) and **does not steal active keyboard focus**.

### ARGUMENTS

- `<FILE>`: Path to the file to display (workspace-relative). Must reside within the allowed repository boundary.

### OPTIONS

| Flag             | Type | Default | Description                                                           |
| :--------------- | :--- | :------ | :-------------------------------------------------------------------- |
| `-l, --line <N>` | u32  | `1`     | Line number to navigate to (1-indexed)                                |
| `-c, --col <N>`  | u32  | `1`     | Column number to navigate to (1-indexed)                              |
| `--split`        | flag | `false` | Open in an adjacent side-by-side split instead of active editor group |
| `--preview`      | flag | `true`  | Open as preview tab (does not pin buffer in VS Code)                  |
| `--json`         | flag | `false` | Output execution result as JSON                                       |

### Examples

```sh
# Reveal a file in a preview tab at line 84
ah agent ui reveal crates/ah-core/src/session.rs --line 84

# Open file side-by-side for comparison
ah agent ui reveal crates/ah-core/src/session.rs --line 120 --split
```

---

## 3. `ah agent ui diff`

### Synopsis

```sh
ah agent ui diff [OPTIONS] [FILE]
```

### DESCRIPTION

Opens a first-class diff comparison view in the user's active editor or WebUI. Can display a side-by-side diff of a specific file or the entire branch diff between the current working tree, base commit, or named snapshots.

### ARGUMENTS

- `[FILE]`: Optional file path to inspect. If omitted, opens the task/branch diff viewer.

### OPTIONS

| Flag            | Type   | Default         | Description                                   |
| :-------------- | :----- | :-------------- | :-------------------------------------------- |
| `--branch <ID>` | string | (active branch) | Branch whose changes should be compared       |
| `--from <REV>`  | string | (base revision) | Base revision or snapshot ID for comparison   |
| `--to <REV>`    | string | `HEAD`          | Target revision or snapshot ID for comparison |
| `--line <N>`    | u32    | (first change)  | Scroll diff viewport to this target line      |
| `--json`        | flag   | `false`         | Output execution result as JSON               |

### Examples

```sh
# Open side-by-side diff for a modified file against branch base
ah agent ui diff src/auth/token.rs

# Open diff between two specific snapshot checkpoints
ah agent ui diff src/auth/token.rs --from snap-checkpoint-1 --to snap-checkpoint-2
```

---

## 4. `ah agent ui comment`

### Synopsis

```sh
ah agent ui comment [OPTIONS] <FILE>
```

### DESCRIPTION

Anchors an interactive question or review thread directly to a line range in `<FILE>`. Integrated with the **Agent Feedback Subsystem**: the editor/WebUI renders an inline comment thread at the specified range with the agent's question, options, and an inline reply box. When the user replies, the answer is delivered back to the agent session with the target coordinates and original question ID.

### ARGUMENTS

- `<FILE>`: Target file path within the workspace.

### OPTIONS

| Flag                      | Type   | Default      | Description                                                           |
| :------------------------ | :----- | :----------- | :-------------------------------------------------------------------- |
| `-r, --range <START-END>` | string | (required)   | Line range to anchor the comment to (e.g. `45-58`)                    |
| `-q, --question <TEXT>`   | string | (required)   | Question or review comment text                                       |
| `--option <LABEL>`        | string | (repeatable) | Structured choice for user to click (can be specified multiple times) |
| `--diff-id <ID>`          | string | (none)       | Anchor thread to a specific diff comparison view                      |
| `--timeout <SECS>`        | u64    | `0`          | Expiration timeout in seconds (0 = no timeout)                        |
| `--json`                  | flag   | `false`      | Output created question ID and metadata as JSON                       |

### Examples

```sh
# Post an inline review question on lines 84-96 with two choices
ah agent ui comment crates/ah-auth/src/token.rs --range 84-96 \
  --question "Is this token refresh call safe against concurrent clock skew?" \
  --option "Safe: handled by broker" \
  --option "Needs 30s leeway buffer"

# Post a free-form question asking for guidance on an unhandled edge case
ah agent ui comment src/parser.rs --range 112-125 \
  --question "Should malformed headers fail closed or return partial AST?"
```

---

## 5. `ah agent ui notify`

### Synopsis

```sh
ah agent ui notify [OPTIONS] <MESSAGE>
```

### DESCRIPTION

Surfaces a non-intrusive notification toast or status banner in the user's active UI. Can optionally include a clickable action button.

### ARGUMENTS

- `<MESSAGE>`: Notification text to display to the user.

### OPTIONS

| Flag                     | Type   | Default | Description                               |
| :----------------------- | :----- | :------ | :---------------------------------------- |
| `-l, --level <LEVEL>`    | string | `info`  | Urgency level (`info`, `warn`, `urgent`)  |
| `--duration <MS>`        | u64    | `5000`  | Toast display duration in milliseconds    |
| `--action-label <LABEL>` | string | (none)  | Clickable button label (e.g. "View Diff") |
| `--action-cmd <CMD>`     | string | (none)  | Command or action to trigger on click     |
| `--json`                 | flag   | `false` | Output execution result as JSON           |

### Examples

```sh
# Display a completion toast with an action to inspect the diff
ah agent ui notify "Milestone M2 passed: 18/18 tests green" \
  --action-label "View Diff" --action-cmd "ah agent ui diff"
```

---

<a id="companion-command-ah-agent-question"></a>

## Companion Command Group: `ah agent question`

### `ah agent question get`

### Synopsis

```sh
ah agent question get [OPTIONS] <QUESTION_ID>
```

### DESCRIPTION

Fetches the complete metadata, target file/line coordinates, question prompt, options, and reply history for a question by its unique ID. Essential when prior turn details or question context have dropped out of the agent's LLM context window after compaction.

### ARGUMENTS

- `<QUESTION_ID>`: Unique identifier of the question (returned by `ah agent ui comment` or notification events).

### OPTIONS

| Flag                | Type | Default | Description                                   |
| :------------------ | :--- | :------ | :-------------------------------------------- |
| `--json`            | flag | `true`  | Output question details as structured JSON    |
| `--wait-for-answer` | flag | `false` | Block until the user has submitted a response |
| `--timeout <SECS>`  | u64  | `30`    | Timeout in seconds when waiting for response  |

### Examples

```sh
# Fetch question details and reply after user notification
ah agent question get q-auth-token-skew-84

# Re-hydrate question details as structured JSON
ah agent question get q-auth-token-skew-84 --json
```

### Sample Output (`--json`)

```json
{
  "question_id": "q-auth-token-skew-84",
  "task_id": "task-auth-refactor",
  "session_id": "ses-impl-1",
  "status": "answered",
  "created_at": "2026-10-06T12:15:00Z",
  "answered_at": "2026-10-06T12:18:22Z",
  "target_coordinates": {
    "file_path": "crates/ah-auth/src/token.rs",
    "start_line": 84,
    "end_line": 96
  },
  "question": "Is this token refresh call safe against concurrent clock skew?",
  "options": [
    { "id": "opt_safe", "label": "Safe: handled by broker" },
    { "id": "opt_add_leeway", "label": "Needs 30s leeway buffer" }
  ],
  "response": {
    "selected_option": "opt_add_leeway",
    "comment": "Let's add the 30s leeway buffer to be safe against cloud drift."
  }
}
```
