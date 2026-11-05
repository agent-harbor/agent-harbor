# Agent Activity TUI PRD — Product Requirements and UI Specification

## Summary

The Agent Activity TUI provides a terminal-first interface for monitoring and interacting with AI agent execution in real-time. Built with **Ratatui**, it displays agent thoughts, tool calls, file edits, terminal output, and status updates using a unified activity stream design. The interface supports both live agent monitoring during execution and post-facto review of completed sessions.

The TUI leverages the same **Ratatui** ecosystem as the main dashboard:

- **ratatui**: Core TUI framework for rendering and layout
- **tui-textarea**: Advanced multi-line text editing with cursor management
- **tui-input**: Single-line input for modals and forms
- **crossterm**: Cross-platform terminal manipulation and event handling

See [`TUI-PRD.md`](TUI-PRD.md) for the main dashboard design, [`ah-agent-record.md`](ah-agent-record.md) for the SessionViewer UI, and [`TUI-Color-Theme.md`](TUI-Color-Theme.md) for the shared color theme and semantic definitions. The choice of UI (SessionViewer vs Agent Activity TUI vs json-normalized) does **not** change how recording works: `ah agent record` always captures stdout/stderr plus shim streams; UIs simply notify the recorder about snapshots and forward shim data.

## Implementation Notes

The Agent Activity TUI has two runtime implementations:

- **PTY Passthrough** (`session_viewer_model.rs`): Used for live agent sessions. The agent's terminal output is mirrored directly via PTY passthrough, providing a live terminal experience. This is the primary path for all interactive agent monitoring in the dashboard.
- **Structured Activity Cards** (`agent_session_model.rs`): Used for recorded/mock sessions and the normalized output mode. Displays the structured timeline view described below with thought cards, tool call cards, file edit cards, etc.

The PTY passthrough mode is simpler but provides the native terminal experience users expect when interacting with live agents. The structured activity card view is used for post-facto review and when ACP protocol events provide structured data.

**Fork support**: The `agent_session_model.rs` includes fork point tracking and instructions card positioning infrastructure, but full fork-and-replay functionality (creating a new session branch from a historical point) is not yet connected to the backend. The UI elements (fork tooltips, instructions card positioning) are implemented.

## Fidelity Requirements

Authoritative requirements, operator request R19 (2026-11-05), `[status:proposed]`
until a human confirms the wording. The full text, the per-state design tables
and the checklist format are in [Activity-View-Fidelity.md](Activity-View-Fidelity.md).
They bind this view as follows:

- **AFID-AREQ1 (preservation).** At every moment, the Agent Activity view carries
  every fact the agent's native TUI shows at that moment: header (model, plan,
  cwd), user prompt, thinking, status line (elapsed, tokens), tool calls,
  outputs, diffs, sub-agents, questions, permission prompts, errors, compaction,
  plan, todos, cost/context, idle.
- **AFID-AREQ2 (power-user posture).** Full tool arguments for every tool, full
  output behind the card's expand control and the Output Inspection Modal, exact
  durations and token counts. Compact first, complete one gesture away.
- **AFID-AREQ3 (no silent drops).** Cards that do not fit the viewport show an
  "N more above/below" marker; the Instructions Card must not displace the
  timeline until nothing is left to show. Truncated lines wrap or carry an
  expand marker.
- **AFID-AREQ4 (order and attribution).** Native order; user prompts stay in the
  timeline; the final reply is an assistant reply, not a THOUGHT; sub-agent
  events appear under their sub-agent; a tool result sits in its call's card.
- **AFID-AREQ5 (goldens assert preservation).** Every golden under
  `crates/ah-tui/tests/__goldens__/` and `agent_session/` that corresponds to a
  native state is paired with a checklist; matching the last accepted output is
  not a pass; missing goldens fail in CI.
- **AFID-AREQ6 (coverage).** Each native state has a scenario for each supported
  agent or a dated waiver in the coverage table.
- **AFID-AREQ7 (truthful indicators).** Card timestamps come from event times;
  unknown context or cost is shown as unknown; a finished command is not
  `RUNNING`.

## Timeline Activity Layout

The Agent Activity interface moves beyond a simple log stream to a structured **Timeline View**. This design uses a vertical line metaphor to connect related events, providing a clear visual narrative of the agent's execution path.

```
    │ │  error: something went wrong                                      │ │
    │ │  error: another failure                                           │ │
    │ ╰───────────────────────────────────────────────────────────────────╯ │
    │   ╭────────────────╮         [click here to fork] ╭───┬───┬───────╮   │
    │ ╭─┤ TASK COMPLETED ├──────────────────────────────┤ ❐ │ ▼ │ 14:24 ├─╮ │
    │ │ ╰────────────────╯                              ╰───┴───┴───────╯ │ │
    │ │  Summary                                                          │ │
    │ │  I have fixed the issue.                                          │ │
    │ │  • Updated permissions                                            │ │
    │ │                                                                   │ │
    │ │   rust                                                       ❐    │ │
    │ │                                                                   │ │
    │ │   fn fix() {                                                      │ │
    │ │       // code...                                                  │ │
    │ │   }                                                               │ │
    │ │                                                                   │ │
    │ ╰───────────────────────────────────────────────────────────────────╯ │
    │ ╭───────────────────────────────────────────────────────────────────╮ │
    │ │ Describe your task...                                             │ │
    │ │                                                                   │ │
    │ │                                                                   │ │
    │ │ ╭────────╮                                   ╭──────┬───────────╮ │ │
    │ ╰─┤ AGENTS ├───────────────────────────────────┤ ⏎ GO │ ≡ OPTIONS ├─╯ │
    │   ╰────────╯                                   ╰──────┴───────────╯   │
    │   ╭──────╮                                        ╭───┬───┬───────╮   │
    │ ╭─┤ READ ├────────────────────────────────────────┤ ❐ │ ▼ │ 14:22 ├─╮ │
    │ │ ╰──────╯                                        ╰───┴───┴───────╯ │ │
    │ │  src/interpose.rs (lines 40-50)                                   │ │
    │ │  src/main.rs (lines 10-20)                                        │ │
    │ ╰───────────────────────────────────────────────────────────────────╯ │
    │   ╭───────────╮                                   ╭───┬───┬───────╮   │
    │ ╭─┤ RAN cargo ├───────────────────────────────────┤ ❐ │ ▼ │ 14:25 ├─╮ │
    │ │ ╰───────────╯                                   ╰───┴───┴───────╯ │ │
    │ │ $ cargo test                                                      │ │
    │ ╰─... (Dimmed Future Event)                                     ...─╯ │
    │                                                                       │
    │    Ctrl+C Stop   Ctrl+D Detach   Ctrl+L Clear   Shift+Enter New Line  │
    └───────────────────────────────────────────────────────────────────────┘
```

### Visual Structure

1. **Layout**: The content is centered with margins (e.g., 2-4 spaces) from the container edges.
   - **Purpose**: Reduces visual clutter and focuses attention on the content.

2. **Hero Card (Active State)**: The active state is highlighted as a "Hero Card".
   - **Purpose**: Displays the **current, ongoing activity** of the agent (e.g. "Running tests...", "Thinking..."). It acts as a "Now Playing" indicator, ensuring the user always knows what the agent is doing right now, regardless of where they are in the history.
   - **Position**: Always docked immediately above the Instructions Card, outside the scrollable timeline area. Not rendered inline in the timeline.
   - **Forking Behavior**: When the Instructions Card is moved up into the timeline to fork the session, the Hero Card remains docked at the very bottom of the view.
   - **Style**: Minimal left accent border (`color:accent`). No status bar or "ACTIVE" badge — the card's position outside the scroll area is sufficient to indicate it's the current action.
   - **Time Indicator**: Elapsed duration (e.g. `00:45`) shown on hover in the card's control area alongside copy button and timestamp. Not always visible — appears with other controls on mouse hover. Upon completion, freezes to show the static **end time**.

3. **Activity Cards**: Events are encapsulated in "Cards" (using box drawing characters).
   - **Borders**: Borders use a neutral/dim color (e.g., `color:border` or `color:muted`) to reduce visual noise.
   - **Background**: The entire screen uses a controlled background color (e.g., `color:base`). This background is applied to **entire rows**, filling margins and empty spaces, ensuring a seamless, non-boxy appearance.
   - **Header**: The top line of the card shows the Event Type (RAN, EDITED, THOUGHT, READ, DELETED, TASK COMPLETED) using a "Floating Box" style.
     - **Title Box**: The title is enclosed in a box that straddles the border line:
       ```
          ╭─────────╮
        ╭─┤ THOUGHT ├─
        │ ╰─────────╯
       ```
     - **Categories**: Uses specialized category labels.
     - **Tool Execution**:
       - **Title**: "RAN" label, colored by final exit code (`color:success` for 0, `color:failure` for non-zero).
       - **Unified Command Display**: The command line itself conveys all status information — no separate pipeline badges or exit code lines. The command is displayed exactly once.
         - **Command Name Coloring**: Each command name in the command line is colored by its exit status:
           - **Success**: `color:success` (green) if the command's exit code is 0.
           - **Failure**: `color:failure` (red) if the command's exit code is non-zero.
           - **Skipped**: `color:muted` (gray) if the command was not executed (pipe broken by prior failure).
           - **Running**: `color:accent` with pulse animation if the command is currently executing.
         - **Pipeline Byte Indicators**: For pipelines (`cmd1 |1.2K| cmd2`), byte count labels are rendered inline between doubled pipe characters (e.g., `|1.2K|`), showing how much data flowed through each pipe. This inline placement works correctly with multi-line pipelines.
           - **Content**: Shows the output size in **bytes** (e.g., `213B`, `1.2K`).
           - **Tooltip**: On mouse hover, displays detailed counts for **bytes**, **tokens**, and **lines**.
           - **Interaction**: Clicking the indicator opens the **Output Inspection Modal** (see [Output Inspection Modal](#output-inspection-modal)).
         - **Stop Button**: A stop button `■` is displayed for running commands.
           - **Style**: `color:dim-error` (idle/completed) or `color:error` (active/hover).
           - **Interaction**: Clicking the button terminates the designated command.
     - **File Edits**:
       - **Title**: "EDITED"
       - **Color**: `color:success` to indicate successful modification.
       - **Content**: Filename (optionally prefixed with a **Nerd Font icon**) and a git-style summary `+A -D`.
     - **File Reads**:
       - **Title**: "READ"
       - **Color**: `color:success` to indicate information retrieval.
       - **Content**: Filename (optionally prefixed with a **Nerd Font icon**) and line ranges.
     - **Deleted**:
       - **Title**: "DELETED"
       - **Color**: `color:success` to indicate successful deletion.
       - **Content**: Filenames (optionally prefixed with a **Nerd Font icon**) and a git-style summary `-D`.
     - **Thought**:
       - **Title**: "THOUGHT"
       - **Color**: `color:success`.
       - **Content**: Markdown content, including bullet lists and code blocks.
     - **User Instructions**:
       - **Title**: "YOU WROTE" for text prompts, "YOU SAID" for audio messages.
       - **Collaborative Mode**: In collaborative sessions, "YOU" is replaced by the developer's name (e.g., "JOHN WROTE", "ALICE PARKER SAID"). The display format (full name, first name, handle) is controlled by configuration.
       - **Collaborative Mode**: In collaborative sessions, "YOU" is replaced by the developer's name (e.g., "JOHN WROTE", "ALICE PARKER SAID"). The display format (full name, first name, handle) is controlled by configuration.
       - **Color**: `color:primary` for the current user. Third-party messages (teammates) use a distinct color (e.g., `color:teammate`) to distinguish them from the user's own actions.
       - **Optimistic State**:
         - When the user submits instructions, a card is immediately created in an **Unconfirmed** state.
         - **Indicator**: A small spinner indicator appears in the lower-right corner of the card.
         - **Confirmation**: Once the server acknowledges the input (via a `TaskEvent`), the card transitions to the **Confirmed** state, and the indicator is removed.
   - **Control Box**: The right side of the header features a tightly segmented control box that also straddles the border line:

   ```
     ╭───┬───┬───────╮
   ──┤ ❐ │ ▼ │ 14:22 ├──
     ╰───┴───┴───────╯
   ```

   - **Structure**: It is divided into segments by vertical lines `│` without extra padding.
     - The vertical delimiters connect to the top and bottom caps using `┬` and `┴` characters.
   - **Segments**:
     1. **Copy Icon**: `❐` (with padding: `❐`).
     2. **Expand Icon**: `▼` (with padding: `▼`).
     3. **Timestamp**: `HH:MM` (dimmed, with padding: `HH:MM`).
   - **Interaction**:
     - **Mouse**: Icons are clickable to trigger their respective actions (Copy, Expand/Collapse).
     - **Keyboard**: When a card is selected, pressing `keys:navigate-right` moves focus to the Control Box buttons. `keys:activate-current-item` triggers the focused button.
   - **Body**: Content is nested within the card.
     - **Commands**: For tools, the full command is displayed on the first line, prefixed with `$`.
       - **Syntax Highlighting**:
         - **Command**: `color:primary`.
         - **Operators** (`|`, `&`, etc.): `color:command-operator`.
         - **Flags** (`-help`): `color:command-flag`.
         - **Arguments**: `color:text`.
       - **Background**: The command line does not use a distinct background color, keeping it clean.
     - **Output**: Command output follows, using the same background color as the card/app to maintain the seamless look.
       - **Colors**: Standard output lines use consistent text color (`color:terminal:stdout` or `color:dim-text`) across all card types. Errors use `color:terminal:stderr`.
     - **Code Blocks** (in markdown cards):
       - **Header**: Header displaying the Language name (left) and a **Copy Button** `❐` (right).
         - **Background**: `color:code-header-bg`.
       - **Background**: Uses distinct, slightly lighter background color (`color:code-bg`) to separate code from text.
       - **Padding**: 1 line of vertical padding (top/bottom) and 1 column of horizontal padding (left/right) around the code content.
       - **Highlighting**: Code content is syntax highlighted.

### Instructions Card (Task Entry)

The Instructions Card allows the user to provide feedback, new instructions, or branch the task. It follows the shared **Task Entry TUI** specification.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md) for detailed behavior, layout, and interaction rules.

- **Context**: In the Agent Activity TUI, this card is inserted into the timeline.
- **Submission Behavior**:
  - When the user submits a prompt (via Enter or the GO button), the following sequence occurs:
    1. A **User Instructions** card is immediately created in the timeline in an **Unconfirmed** state (optimistic UI).
    2. The task entry text area is **cleared** to prepare for the next input.
    3. The action bar buttons (GO, OPTIONS) are replaced with a **STOP** button to allow canceling the agent's execution.
  - The STOP button remains visible while the agent is processing. Once the agent completes its turn or is stopped, the action bar returns to showing GO and OPTIONS buttons.
- **Forking**: Moving the card up/down (`keys:move-to-previous-snapshot`/`keys:move-to-next-snapshot`) changes the fork point for the new instructions.
  - **Forking Tooltip**:
    - **Trigger**: Displayed immediately when the mouse hovers over the whitespace between two activity cards.
    - **Content**: "Click here to fork".
    - **Style**:
      - **Text**: `color:tooltip`
      - **Background**: `color:tooltip-bg`
      - **Position**: Appears on top of other content, positioned relative to the card's right-side buttons as shown in the `Terminal Activity Layout` example above.
    - **Behavior**:
      - **Expiration**: The tooltip automatically hides after **5 seconds** of mouse inactivity.
      - **Interaction**: Clicking the tooltip moves the **Instructions Card** to the insertion point between the two cards, enabling the user to fork the session from that specific point (equivalent to keyboard positioning).

### Footer

- **Position**: Fixed at the very bottom of the screen, spanning the full width.
- **Unified across views**: The footer is now **identical** in the native
  SessionViewer view and the Agent Activity view, so it stays stable across a
  runtime UI switch. Both views render the same spine through a single shared
  renderer:

  ```text
   ⛨ N halts prevented • ◳ N changes recorded · S MB          Context: N%   <switch>
  ```

- **Content**:
  - **Left (always visible; see "When the row is too narrow")**: The session-health indicators.
    - **Halts Prevented**: The running count of prevented halts for the session
      (e.g. `⛨ 3 halts prevented`) — every time Agent Harbor kept the session
      progressing via anti-halting, the LLM proxy's silent recovery, a
      loop-driver restart, or a Manager reply. Definition and counting in
      [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md); this indicator
      replaces the former raw snapshot count. Activating it opens the
      [Session Analytics](Session-Analytics.md) session view.
    - **Changes Recorded**: The session's recorded-change count (filesystem
      snapshots, one per top-level tool execution) and the disk space they
      consume (e.g. `◳ 5 changes recorded · 412 MB`), per
      [`Session-Analytics.md`](Session-Analytics.md) §Snapshots & disk
      footprint. Activating it opens the
      [recorded-changes management modal](#snapshot-management-modal).
  - **Right**: **Context Usage** — the percentage of the agent's context window
    consumed (e.g. `Context: 45%`), followed by the runtime view-switch
    affordance slot (the `Switch to <Agent> TUI` label, the passive
    `<Agent> (ACP)` label, or nothing). Context Usage is sourced from **live
    token usage**: it is `round(100 × tokens_used / context_window)` where
    `tokens_used` accumulates the per-turn input/output token counts reported by
    `SessionEvent::TurnComplete`, and `context_window` is the model's context
    limit (default 200K). When no token source is attached, `Context: N%` is
    hidden rather than showing a fabricated number.
- **When the row is too narrow**: The bar never clips a label mid-word. When
  the whole spine does not fit, it gives up whole segments, in this order:
  1. the scroll indicator;
  2. the long health labels, replaced by compact ones that keep the glyph and
     the count (`⛨ 3 • ◳ 5 · 412 MB`);
  3. the disk size (`⛨ 3 • ◳ 5`);
  4. the changes segment, then the halts segment;
  5. `Context: N%`, last of all.

  The switch-affordance slot and `Context: N%` keep their right-docked place
  while the health group degrades. The slot is shown whenever the row has room
  for it and is never shortened; a row too narrow for it omits it, and the
  spine then lays out in the whole row by the same order, so a row just too
  narrow for the slot may show `Context: N%` and the compact halts again.

  The live recorder's native view is the one exception: there the slot holds
  the switch affordance, the inbox segment and the leader caption
  ([`ah-agent-record.md`](ah-agent-record.md) §6.0.5 LRK-AREQ5). Before any of
  the steps above, its caption shortens to `<leader> AH commands` and then its
  affordance to `AH TUI`; the steps above then apply beside those short forms.
  A row too narrow for them even without any indicator gives up the switch
  affordance, then the inbox segment, then the caption, and the spine lays out
  in the room left.

  The exit-confirmation prompt, which replaces the bar, keeps its prompt whole
  and degrades the health group before it in the same order; only a row
  narrower than the prompt itself clips it.

- **Removed from the bar**:
  - The vi-style `EDITING`/`SEARCH`/`NORMAL` **mode indicator** — deleted.
  - The **inline shortcut chips** (`F1 Dashboard  F2 Context  Alt+↑↓ Select
Ctrl+↑↓ Fork`) — moved into the `?` help modal (see
    [Keyboard Shortcuts](#keyboard-shortcuts)).
  - The `Target: main` branch label — no longer shown in the bar.
- **Overlays that replace the base bar** (unchanged behavior): the native
  exit-confirmation prompt, the incremental-search footer, and the fork tooltip.
- **Style**:
  - **Status Info**: Uses `color:muted` for labels and `color:text` for values.
    High context usage (≥80%) is highlighted in `color:warning`, ≥95% in
    `color:error`.
  - **Halts Prevented**: Count in `color:success` (it represents recoveries that
    kept the session alive); zero is rendered in `color:muted`.
  - **Changes Recorded**: Uses `color:muted` for the label/icon and `color:text`
    for values.
  - **Switch affordance**: The interactive `Switch to <Agent> TUI` label uses
    `color:accent`; the passive ACP label uses `color:muted`.
  - **Scroll indicator**: When the timeline shows a scroll-position indicator, it
    is docked just left of `Context: N%` and is shown only while scrolling is
    possible, so it never shifts the health indicators.
  - **Background**: Matches the app surface. Uses a one-column gutter on each
    edge.

### Real-Time Behavior

- Cards slide in from the bottom.
- The view automatically tracks the newest event when the user hasn't scrolled up.
- Scrolling to the bottom of the activity stream automatically activates the auto-follow behavior.
- "Hero Status" (current action) can stick to the bottom of the view if the user scrolls up to review history.

### Inline Blocking-Question Card

> **Fidelity (AFID-AREQ1, AFID-AREQ4):** the card must carry everything the native
> question screen shows: question text, every option with its description and
> preview, the recommended option, single/multi-select, and the free-text
> field. Permission prompts get the same treatment (action, command or path,
> choices, and the recorded decision). See
> [Activity-View-Fidelity.md](Activity-View-Fidelity.md#native-states).

A synchronous, blocking `agentQuestion` (the third-party agent asked the user a question through
its own mechanism and **blocked its own turn** until answered — see
[Agent-Question-Automation.md](Agent-Question-Automation.md)) is rendered as an **inline,
answerable card in the activity timeline** when the question's category is **not** in the task's
`--auto-answer` set. There is precedent for interactive answering in the sudo-approval flow, but
that is a modal prompt; this card is **inline in the timeline**, in place, keyed off the
proposed `SessionEvent::AgentQuestion` event:

- Header label **"AGENT QUESTION"**, drawn with the **blocked** accent (`color:warning` /
  `color:failure` left border) rather than a normal-activity border — the agent is **stopped**
  waiting for this answer, not merely reporting progress.
- The card body renders the prompt and, per the question kind, a selectable option list
  (single/multi-choice with the cursor/selection model used elsewhere in the TUI), a free-text
  input line, or a y/n confirmation.
- The user answers **in place** (arrow/enter for choices, typed text + enter for free-form, y/n
  for confirmation); on submit the answer is delivered through `Session::deliver` and the agent
  **unblocks and continues**. The submitted answer then renders as a normal "YOU RESPONDED"
  entry in the timeline.
- A dedicated input minor mode governs focus while the card is active (analogous to
  `MODAL_NAVIGATION_MODE` but scoped to the inline card); see §4 Input Minor Modes.

**Inbox-on-stop.** If the session **stops / goes dormant** on an unanswered blocking question,
it is routed to the **Input-Required inbox** exactly like a session whose agent **ended its
turn** awaiting user action — reusing the `SessionAwaitingInput` → blocked-bucket / `WebUiInbox`
routing in [Notification-Routing.md](Notification-Routing.md). It sorts into the **blocked
(agent stopped)** bucket ahead of async feedback requests. Answering it (inline once reopened,
or from the inbox surface) delivers through the same `Session::deliver` path, resuming the
session if dormant.

### Dimmed / Discarded Events

When a session is forked (by moving the Instructions Card up), events below the fork point are rendered in a "Dimmed" state:

- **Border**: `color:dim-border`.
- **Text/Icons**: `color:dim-text`.
- **Background**: Standard background, but content lacks vibrant coloring.
- **Purpose**: Visualizes that these events are part of a discarded timeline branch.

### Theme Colors

The Agent Activity TUI uses the shared color theme defined in [`TUI-Color-Theme.md`](TUI-Color-Theme.md). The following mappings define how specific UI elements use these semantic roles:

#### Syntax Highlighting (TUI Specific)

- **Commands**: `color:primary`
- **Arguments**: `color:text`
- **Flags**: `color:accent`
- **Operators**: `color:warning`

#### Standard Syntax Highlighting

- **Keyword**: `color:syntax:keyword`
- **String**: `color:syntax:string`
- **Function**: `color:syntax:function`
- **Type**: `color:syntax:type`
- **Variable**: `color:syntax:variable`
- **Constant**: `color:syntax:constant`
- **Comment**: `color:syntax:comment`

#### Terminal Output

- **Stdout**: `color:terminal:stdout`
- **Stderr**: `color:terminal:stderr`
- **Command**: `color:terminal:command`
- **Success**: `color:terminal:success`
- **Failure**: `color:terminal:failure`
- **Warning**: `color:terminal:warning`
- **Info**: `color:terminal:info`

#### Specific Functional Roles

- **Keyboard Shortcuts**:
  - **Key**: `color:primary`
  - **Action Name**: `color:muted`
- **File Operations**:
  - **Added/Modified**: `color:accent`
  - **Deleted**: `color:error`
  - **Read**: `color:accent`
- **Command Elements**:
  - **Flag**: `color:accent`
  - **Operator**: `color:warning`
  - **Confirm Action**: `color:accent`
- **UI Elements**:
  - **Tooltip Text**: `color:tooltip`
  - **Tooltip Background**: `color:tooltip-bg`
  - **Stderr Gutter Background**: `color:gutter:stderr:background`
  - **Stderr Gutter Foreground**: `color:gutter:stderr:foreground`

## Reference Implementation

To visualize the intended design and behavior, we provide Python reference scripts that render the UI states in a terminal. These scripts demonstrate the layout, color palette, and animation concepts.

- `tui_mockup.py`: Renders a static mockup of the Agent Activity interface, adapting to the current terminal size.

### Output Inspection Modal

A dedicated modal for examining large or complex command outputs, triggered by clicking the **Output Size Indicator**.

This modal reuses the standard **`tui-textarea`** component **in read-only mode**. Its core behavior (scrolling, selection, search, keybindings) is described in [`TUI-PRD.md`](TUI-PRD.md).

- **Content View**:
  - **Text**: Displayed using `tui-textarea` with syntax highlighting.
    - **Stderr**: Lines containing at least one character of stderr output are indicated by a `color:gutter:stderr:background` colored gutter.
  - **Binary**: Displayed as a two-column hex viewer (Hex bytes | ASCII representation).
    - **Stderr**: Individual bytes/characters from stderr are color-coded in `color:error`.

### Snapshot Management Modal

A modal for inspecting and reclaiming the disk space consumed by a session's filesystem
snapshots, triggered by activating the **Snapshots & Disk** footer indicator (or via the
session viewer's `Ctrl+Shift+S`, see [`ah-agent-record.md`](ah-agent-record.md)).

```
   ╭─ Snapshots — 5 snaps · 412 MB ──────────────────────── reclaimable: 268 MB ─╮
   │  [ ] 14:02  M1 baseline                 88 MB   (40 MB reclaimable)          │
   │  [x] 14:09  after cargo build          156 MB  (156 MB reclaimable)          │
   │  [x] 14:18  pre-test                     72 MB   (72 MB reclaimable)         │
   │  [ ] 14:24  ▶ current (active)           96 MB   — pinned                    │
   │  [ ] 14:21  branch point (2 children)    —       — pinned                    │
   ├──────────────────────────────────────────────────────────────────────────────┤
   │  Selected: 2 · frees 228 MB                          [ Delete Selected ] [Esc]│
   ╰──────────────────────────────────────────────────────────────────────────────╯
```

- **Snapshot list**: one row per snapshot showing timestamp, label, on-disk size, and the
  **reclaimable** bytes (what is actually freed if deleted — less than nominal size when the
  provider shares CoW blocks). The methodology is defined in
  [`Session-Analytics.md`](Session-Analytics.md) §Snapshot Disk Accounting & Reclamation.
- **Selection**: multi-select with checkboxes; a header line shows total count, total size,
  and total reclaimable across the session.
- **Pinned snapshots**: the current/active snapshot and branch points with live descendants
  are **pinned** (non-deletable) to protect time-travel and branch flows; their rows are
  rendered with `color:muted` and cannot be checked.
- **Delete & reclaim**: `Delete Selected` removes the checked snapshots, then recomputes and
  live-updates the footprint in the footer indicator and the modal header. A confirmation
  step precedes irreversible deletion.
- **Footer**: shows the selected count and bytes that will be freed.
- **Color**: reclaimable bytes in `color:text`; pinned rows in `color:muted`; the destructive
  action in `color:error`.

> The same data and reclamation operation back the WebUI snapshot management surface; see
> [`WebUI-PRD.md`](WebUI-PRD.md) (AgentHarborFS Snapshot Browser). The full Analytics screen is
> reachable from the dashboard — see [`TUI-PRD.md`](TUI-PRD.md) and
> [`Session-Analytics.md`](Session-Analytics.md).

### Share Popup

The terminal counterpart of the WebUI top-bar Share control. Triggered by
`keys:share-session` (Default: `Ctrl+Alt+S`) while viewing a session, it lets a
terminal user share the running (or completed) session without leaving the TUI. The
popup mirrors the [WebUI Share menu](Session-Sharing.md#the-share-control-webui-top-bar):

- **Share mode**: a segmented choice — **View only**, **Can suggest**, or **Can
  drive**. For a completed session only **View only** is offered.
- **Who can open the link**: a scope choice gated by the tenant policy — _Anyone
  with the link_, _Signed-in users_, or _People in {org}_. Scopes the caller may not
  mint are disabled; picking _Anyone with the link_ requires an explicit confirm.
- **Expiry**: a TTL selector — _1 hour / 24 hours / 7 days / no expiry_.
- **Copy link**: mints the permalink via `POST /api/v1/sessions/{id}/shares` (if not
  already minted for this mode+scope+TTL) and yanks it into the kill ring / system
  clipboard. The origin is resolved from the server's `service-base-url` /
  `sharing.share-base-url`, so self-hosted servers produce links under their own
  domain.
- **Manage**: a second page listing active links (mode/scope/expiry) with per-link
  **Revoke**, and the live **participant roster** (viewing / suggesting / driving)
  with per-participant **Remove** and **Downgrade to suggest / view**.

While any share is active, the footer shows a small **shared** badge with the
current external-viewer count, matching the WebUI badge. The popup drives the same
[REST surface](Session-Sharing.md#rest-surface) and origin resolution as the
[`ah session share`](CLI.md#ah-session-share) CLI command.

## Inbox and Progress in the Status Line

☐ Proposed (2026-10-23). The window that follows a session is the terminal's
equivalent of the WebUI task-details page, and offers the same means to decide
(FM-AREQ17 in [Manager-Agent.md](Manager-Agent.md#fm-areq17-the-session-window-is-the-task-details-page-of-the-terminal)):

- **Inbox controls.** A segment at the left of the status line, before the
  session-health indicators: `‹ N ›` — the count of inbox items waiting for the
  operator, between Prev and Next. They walk the server's inbox order with the user's
  default cursor ([Inbox-Prioritization.md → CLI and Streaming](Inbox-Prioritization.md#cli-and-streaming));
  the count takes the blocked accent while any item's agent is stopped. Keys:
  `keys:inbox-next` (`Alt+]`) and `keys:inbox-prev` (`Alt+[`). `‹` and `›` are
  click targets doing what the keys do, and in the live recorder's native view
  these two keys are the only Agent Harbor keys that need no leader; the
  segment, its keys and its buttons are present only while inbox navigation is
  available ([`ah-agent-record.md` §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)
  LRK-AREQ7).
- **Progress trackers.** For a session working on a plan, `M4/9` with the current
  milestone's deliverables done/total, as the WebUI breadcrumb's progress bar.
  Activating it opens the **progress popup** — an `ah-mux-ah` overlay with the
  Milestones and Sessions views of the WebUI's Task Progress Viewer — and, from a
  milestone, its review record (Spec Changes, Tests, Implementation Details;
  [Milestones-Files.md → Review Record](Milestones-Files.md#review-record)). All of
  it is parsed from the plan, never generated
  ([WebUI-PRD.md → No LLM-generated screens](WebUI-PRD.md#no-llm-generated-screens)).
- **The item on arrival.** When Next brings a waiting session to this window, its
  question card is shown above the Instructions Card, with the manager's draft when
  there is one, and the session's executive summary leads when the operator is
  unfamiliar with it, exactly as on the task-details page
  ([Inbox-Prioritization.md → The Operator's Memory of a Session](Inbox-Prioritization.md#the-operators-memory-of-a-session)).

**What Next does to the screen.** It brings the target session to the front through
Agent Harbor's multiplexer abstraction (FM-AREQ18), in this order:

1. If a window or pane of the enclosing multiplexer already shows that session — it
   carries the session's pane marker (`@ah_attach_session` on tmux; the backend's
   marker or window title elsewhere) — focus it.
2. Otherwise this window switches to following the target session itself: the
   session TUI renders any session's live terminal and activity from the server's
   recorded stream, as the WebUI task page does, so it needs no local process, no
   workspace and no SSH. `Alt+[` returns to the previous one.
3. With `inbox.navigation = "open"`, step 2 instead opens a new window or pane for
   the target per the launch split mode.

The tree of live work and the inbox groups that navigation walks are provided per the
multiplexer's tier
([TUI-Multiplexers-Overview.md → the three navigation tiers](Terminal-Multiplexers/TUI-Multiplexers-Overview.md#optional-capabilities-and-the-three-navigation-tiers)).

This works for every session the server knows — including agents started outside a
task with the direct `ah <agent>` launchers, which register their sessions and
stream their recordings like any other.

## Keyboard Shortcuts

The Agent Activity TUI follows the standard keyboard operations defined in [`TUI-Keyboard-Shortcuts.md`](TUI-Keyboard-Shortcuts.md).

### Global Help

Press `?` to open the keyboard-shortcut help modal, which lists the
session-viewer controls that were previously shown as inline footer chips —
`F1 Dashboard`, `F2 Context`, `Alt+↑↓ Select`, `Ctrl+↑↓ Fork` — plus the
runtime view-switch controls `F4` (switch native ⇄ Agent Activity UI), `F6`
(view switcher), and `Ctrl+Shift+T` (sandbox execution follower). Key labels are
sourced from the live keymap so user overrides are reflected. `?` opens the
modal from the timeline/control focus (while the Instructions input is focused,
`?` is a literal character); any key dismisses it. The same `?` help modal is
available in both the native SessionViewer view and the Agent Activity view,
except in the **live recorder's native view**, where a bare `?` is the agent's
and leader `?` opens the command palette instead
([`ah-agent-record.md` §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder),
LRK-AREQ1 and LRK-AREQ4).

### Context-Specific Bindings

The following bindings are specific to the Agent Activity view:

### Global Navigation

Since the "Up" and "Down" keys are reserved for cycling through the prompt history in the Input Field (standard shell behavior), the TUI uses specific modifiers for navigation:

- **Timeline Scrolling**:
  - **keys:scroll-up-one-screen / keys:scroll-down-one-screen**: Scroll the timeline view page by page.
  - **keys:scroll-line-up / keys:scroll-line-down**: Scroll the timeline view line by line.
  - **keys:scroll-to-top / keys:scroll-to-bottom**: Jump to the first/last activity event.

- **Card Selection**:
  - **keys:navigate-up / keys:navigate-down**: Move selection focus between Activity Cards.
    - **Off-screen Behavior**: If the currently selected card is outside the visible viewport, pressing `keys:navigate-down` selects the **topmost visible card**, and pressing `keys:navigate-up` selects the **bottommost visible card**. This ensures the selection "enters" the screen from the appropriate edge.
  - **keys:navigate-right**: When a card is selected, move focus to the Control Box buttons (Copy -> Expand).
  - **keys:navigate-left**: Return focus from Control Box to the Card.
  - **keys:activate-current-item**: Trigger the default action for the selected card or focused button.

- **Forking (Instructions Card)**:
  - **keys:move-to-previous-snapshot / keys:move-to-next-snapshot**: Move the **Instructions Input Card** up or down in the timeline to select a fork point.
    - **Off-screen Behavior**: If the Instructions Card is currently docked or positioned outside the visible viewport, pressing `keys:move-to-next-snapshot` moves it to the **topmost visible insertion point**, and pressing `keys:move-to-previous-snapshot` moves it to the **bottommost visible insertion point**.

### Search and Filtering

- **keys:incremental-search-forward**: Open incremental search mode.
  - **Behavior**: Temporarily replaces the status bar (footer) content with the incremental search input box.
  - **Navigation**: While search is active:
    - Pressing `keys:incremental-search-forward` again navigates to the **next** match.
    - Pressing `keys:incremental-search-backward` navigates to the **previous** match.
    - Pressing `keys:dismiss-overlay` exits incremental search mode and returns to viewport position before starting the search.
    - Pressing `keys:activate-current-item` selects the current match and exits incremental search mode. The viewport stays at the selected match.
  - **Footer Help**: Aligned to the right edge of the screen: "keys:incremental-search-forward Next • keys:incremental-search-backward Prev • keys:activate-current-item Select • keys:dismiss-overlay Cancel"

## 4. Input Minor Modes

These modes map precise `KeyboardOperation`s to the interaction model. The following lists reflect the exact operations defined in the implementation, using the `keys:operation-name` notation.

### 4.1 `ACTIVITY_STREAM_MODE`

Active when the activity timeline is focused (default state).

- **Navigation**:
  - `keys:move-to-previous-line`, `keys:move-to-next-line`: Select previous/next activity card.
  - `keys:scroll-up-one-screen`, `keys:scroll-down-one-screen`: Scroll the timeline view page by page.
  - `keys:move-to-beginning-of-document`, `keys:move-to-end-of-document`: Jump to the first/last activity event.
  - `keys:move-to-previous-snapshot`, `keys:move-to-next-snapshot`: Move the Instructions Card up/down to select a fork point.
- **Selection**:
  - `keys:navigate-right`: Move focus from the card to its Control Box (right).
- **Search**:
  - `keys:incremental-search-forward`: Open the forward direction incremental search overlay.
  - `keys:incremental-search-backward`: Open the backward direction incremental search overlay.
- **System**:
  - `keys:copy`: Copy the content of the selected card.
  - `keys:stop`: Pause/Stop the agent execution.
  - `keys:share-session`: Open the [Share Popup](#share-popup) for this session.

### 4.2 `DRAFT_TEXT_EDITING_MODE`

Shared with Task Entry. Active when the Instructions Card text area is focused.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#41-draft_text_editing_mode) for the complete list of text editing operations.

**Note**: Operations not handled by this mode (e.g., `keys:move-to-previous-snapshot` for forking) fall through to `ACTIVITY_STREAM_MODE`.

### 4.3 `DRAFT_TEXTAREA_TO_BUTTONS_MODE`

Shared with Task Entry. Handles the transition from Text Area to Action Bar.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#42-draft_textarea_to_buttons_mode).

### 4.4 `DRAFT_BUTTON_NAVIGATION_MODE`

Shared with Task Entry. Active when an Action Bar button is focused.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#43-draft_button_navigation_mode).

### 4.5 `CONTROL_BOX_MODE`

Active when focus is within a card's Control Box (e.g., on the "Copy" or "Expand" buttons).

- `keys:navigate-left`: Return focus from Control Box to the Card (Left).
- `keys:navigate-right`: Cycle focus between Control Box buttons (Right).
- `keys:activate-current-item`: Trigger the focused button (Copy, Expand, etc.).

### 4.6 `SEARCH_MODE`

Active when the incremental search overlay is visible.

- `keys:incremental-search-forward`: Jump to next match.
- `keys:incremental-search-backward`: Jump to previous match.
- `keys:activate-current-item`: Select current match and exit search mode.
- `keys:dismiss-overlay`: Cancel search and return to original position.

### 4.7 `MODAL_NAVIGATION_MODE`

Shared with Task Entry. Active when a selection modal (Agent, Repository, Branch) is open.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#44-modal_navigation_mode).

### 4.8 `MODEL_SELECTION_MODE`

Shared with Task Entry. Active specifically for the Model Selection dialog.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#45-model_selection_mode).

### 4.9 `SNAPSHOT_MANAGEMENT_MODE`

Active when the [Snapshot Management Modal](#snapshot-management-modal) is open. Follows the
same conventions as `MODAL_NAVIGATION_MODE`.

- `keys:navigate-up` / `keys:navigate-down`: Move selection between snapshot rows (pinned rows are skipped for toggling but remain visible).
- `keys:activate-current-item`: Toggle the checkbox on the focused row.
- `keys:dismiss-overlay`: Close the modal without deleting.
- A confirmation prompt guards the destructive delete action; `keys:activate-current-item` confirms, `keys:dismiss-overlay` cancels.

## Footer Shortcuts (`?` help modal)

The shortcut hints are **not** shown inline in the footer bar (the bar carries
the session-health metrics and `Context: N%` only — see [Footer](#footer)).
Pressing `?` opens the keyboard-shortcut help modal, which lists the
context-sensitive shortcuts with key labels sourced from the live keymap:

- **Navigation**: `keys:navigate-up`/`keys:navigate-down` Select Card •
  `keys:move-to-previous-snapshot`/`keys:move-to-next-snapshot` Fork •
  `F1` Dashboard • `F2` Context sidebar
- **View switching**: `F4` switch native ⇄ Agent Activity UI • `F6` view
  switcher • `Ctrl+Shift+T` sandbox execution follower
- **Search Mode** footer: `keys:incremental-search-forward` Next •
  `keys:incremental-search-backward` Prev • `keys:activate-current-item` Select •
  `keys:dismiss-overlay` Cancel

## Configuration

The Agent Activity TUI is configured through the same settings system as the main dashboard:

### Activity Display Settings

```toml
# Number of visible terminal output rows when collapsed
agent-activity-collapsed-terminal-height = 5
agent-activity-collapsed-diffs-height = 5
```

## Integration Points

### ACP Protocol Events

The activity display consumes ACP protocol events and translates them to the unified activity stream:

- `session/update` notifications with `thought`, `tool`, `log`, `file`, `terminal` content
- Tool call lifecycle events (`tool_use`, `tool_result`)
- Status change notifications
- Error and completion events

### SessionViewer Relationship

The Agent Activity TUI is a full alternative to the standard SessionViewer UI (described in [`ah-agent-record.md`](ah-agent-record.md)). It covers all functionality of the SessionViewer while providing a specialized experience for ACP-based agents with structured data (thoughts, tools, files).

**Runtime switching (not a start-up choice).** The Agent Activity TUI and the
native-terminal SessionViewer are two views of the **same running session**, and
the user flips between them at run time — via a keyboard shortcut
(`keys:toggle-agent-activity-ui`) or by clicking the switch affordance in the
footer — without restarting the session. The footer affordance names its
**destination** and is prefixed with the resolved key hint (the key currently
bound to `keys:toggle-agent-activity-ui`, honoring user overrides): the native
SessionViewer shows "`<key> Switch to AH TUI`" (e.g. `F4 Switch to AH TUI`), and
the Agent Activity TUI shows "`<key> Switch to <agent> TUI`" naming the recorded
third-party agent (e.g. `F4 Switch to Codex TUI`, `F4 Switch to Claude TUI`;
the agent name uses a concise form so the label and the trailing footer status
both fit), falling back to "`Switch to Native TUI`" when the agent identity is
unknown. Both views stay consistent while the
other is hidden: the SessionViewer keeps ingesting PTY bytes into its vt100
`TerminalState`, and the Agent Activity TUI keeps ingesting the structured
`SessionEvent` stream.

**The switch is offered only when there is a native view to switch to.** A
session has a native SessionViewer to flip to when it carries a recorded
third-party-agent terminal — the record/replay path (`ah agent record`, `.ahr`
replay), which seeds the vt100 `TerminalState` from the recorded terminal (this
includes recordings of an unrecognized agent, whose Activity footer then shows
the generic "`Switch to Native TUI`"). **Structured-only sessions have no native
view** — most notably the ACP interactive path, which produces only a structured
`SessionEvent` stream and never feeds a PTY into the native `TerminalState`, so
that view would be permanently empty. For those sessions the footer switch
affordance is **not drawn on either view**, the `keys:toggle-agent-activity-ui`
toggle and the footer-click switch are **inert** (the user cannot land on the
empty native view), and the status-bar view switcher **omits the native entry**
so its cycle can never reach it. The Agent Activity UI is simply the whole UI in
that case. In a structured-only **ACP** session the footer's right-side slot —
where the switch affordance would otherwise sit — instead shows a **passive,
non-interactive** label naming the bridged ACP agent, formatted `<agent> (ACP)`
(e.g. `Codex (ACP)`, `Claude (ACP)`). It is informational only (no hit zone;
clicking it does nothing) and identifies which underlying agent the ACP client is
bridging. Because `ah acp client` models every agent generically, the name is
derived from the launch-command **binary** (its file stem, mapped to the known
agent when recognized — e.g. `codex-acp` → Codex, `claude-code-acp` → Claude,
`opencode-local` → OpenCode — else shown verbatim, e.g. `mock-agent`).

When the Agent Activity view is opened for a session that
has already been running (or for a recorded `.ahr`), it **catches up from the
recorded session events** — reconstructing the timeline from the AHR event stream
(or the daemon's paginated events API, see
[`Auto-Daemonization.md`](Auto-Daemonization.md)) and then following live —
exactly the way the WebUI catches up with an existing session (see
[`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)).

`ah agent record` and the direct launchers choose only the **initial** active
view:

- **SessionViewer UI** is the initial view for `--agent-ui-style=native` (the
  default) and for `--output text`.
- **Agent Activity TUI** is the initial view for `--agent-ui-style=ah` and for
  ACP-based agents; `--output normalized-text` selects the non-interactive
  normalized stream, which has no runtime switch.

The json-normalized / non-interactive output path is unaffected by the switch.

### Filesystem Integration

- **Snapshot Creation**: Automatic snapshots on file edits (when enabled)
- **Workspace Navigation**: Quick file opening from activity events. Clicking a
  file path in an activity card opens the file per
  [`Click-To-Open-File.md`](Click-To-Open-File.md) — in the configured `$EDITOR`
  via the active multiplexer, or as an in-viewer split view when no multiplexer
  is present.
- **Diff Viewing**: Inline diff display for file changes
- **Branch Operations**: Create branches from activity points

## Performance Considerations

- **Event Buffering**: Efficient buffering of high-frequency events
- **Lazy Rendering**: Only render visible activity items
- **Memory Management**: Bounded history with configurable limits
- **Smooth Scrolling**: Optimized scrolling animations
- **Background Processing**: Non-blocking event processing

## Error Handling and Status

- **Connection Status**: Clear indicators for ACP connection state
- **Event Processing Errors**: Graceful handling of malformed events
- **Terminal Resize Handling**: Proper layout adaptation

## Future Extensions

- **Collaborative Sessions**: Multiple users viewing the same activity stream
- **Activity Recording**: Save and replay activity sessions
- **Real-time Collaboration**: Live cursor and annotation sharing

This Agent Activity TUI PRD provides the foundation for a rich, real-time agent monitoring experience that integrates seamlessly with Agent Harbor's existing UI patterns and the ACP protocol requirements.
