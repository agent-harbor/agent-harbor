---
title: TUI Dashboard MVP
status: draft
last_updated: 2026-10-21
---

# TUI Dashboard MVP

## Summary

This document defines the minimum UX and default behaviors required for the
dashboard screen, the card grid that the manager window opens with
`keys:open-dashboard` ([TUI-PRD.md → Window Kinds](TUI-PRD.md#window-kinds-pinned-and-manager)),
to be productive:

- A larger dashboard grid that supports up to 4 rows x 2 columns where terminal height allows
- A clear “needs follow-up prompt” completion cue for tasks that end waiting on reprompt/login
- Human-meaningful task names on cards (no task-id in compact view)
- A safe default Codex model selection that works with ChatGPT-account Codex sessions
- Auto-refreshing agent catalogs so newly installed agents appear without restarting (proposed, approval pending)
- Robust task lifecycle transitions and tmux cleanup for long-running daily-driver usage
- Repository path selection UX that supports manual entry plus directory-level suggestions

Implementation tracking and verification live in `TUI-Dashboard-UX.plan.org`.

## Goals

- Make it obvious when a task needs the next prompt.
- Make task cards readable and easy to click in typical 80x24 terminals while scaling to 2 columns on wider terminals.
- Ensure new tasks start with a sensible “best models” default combination.
- Ensure the agent list stays current during long-running dashboard sessions.
- Keep task lifecycle signals accurate (`Running` -> `Completed`/`Failed` -> `Clear`) and avoid tmux orphan accumulation.

## Non-goals

- “Merge” (third-agent) arena mode.
- A fully user-configurable dashboard grid (beyond the fixed up-to-4-row / 2-column MVP).
- Solving every terminal/multiplexer mouse quirk in every emulator (a documented
  toggle/workaround is acceptable for MVP).

## Requirements

### R1: Up-to-4-row grid with 2 columns

- Existing tasks render as a grid capped at 4 rows and 2 columns (max 8 visible cards).
- On narrow terminals a single-column layout is used; wider terminals use the full 2-column grid.
- Card geometry MUST increase click targets and readability relative to the previous layout.
- If more tasks exist than the current grid can show, scrolling MUST move by row and keep selection stable.

### R2: “Needs follow-up prompt” visual cue

- A task that reaches a provider “waiting for user input/reprompt/login” state MUST transition
  to a completed card state (`Completed` + `Clear`) even when no explicit terminal status arrives.
- The resulting card MUST be visually distinct from running tasks.
- The cue MUST be visible without opening a details modal.
- Recommended cue: done icon + success (green) border/title/status styling.

### R3: Task names (no task-id on compact cards)

- Compact task cards MUST NOT show the task id.
- The card title SHOULD derive from an informative one-line summary of activity/prompt text rather than blindly using the first sentence.
- Title summarization SHOULD prefer actionable task statements over meta/status chatter.
- Arena and multi-agent tasks MAY add a lightweight prefix to the title to aid scanning.

### R4: Default draft agent behavior (non-arena by default)

- The new draft card defaults to arena mode disabled.
- Fresh users (no `default_agents` configured) start with no pre-selected model (`AGENTS` placeholder).
- After the agent catalog loads, drafts that are still empty auto-select the best available agent
  (priority: Claude > Codex > OpenCode > first available).
- If `default_agents` is configured, the draft keeps the primary provider only (no implicit arena)
  and normalizes model IDs by stripping effort suffixes for launch compatibility.
- When arena mode is enabled, the UI SHOULD pick a default opponent model (Claude):
  - model id: `opus`
  - display name: "Claude Opus 4.6"
- For Claude-primary arena drafts, Codex opponent preference currently targets `gpt-5.2-codex`
  first and falls back to other available Codex variants.
- If the exact default models are unavailable in the local catalog, the UI SHOULD fall back
  to the best available model within the same provider family.
- Agent catalogs SHOULD auto-refresh while the dashboard is open so newly installed agents
  appear without restarting. A refresh starts no program ([ACP.md](ACP.md), "Model Discovery
  & Routing") (proposed, approval pending).

### R5: tmux ergonomics (scrollback and selection)

- Users MUST be able to access tmux scrollback and copy-mode selection while using the
  dashboard.
- If perfect interop is not possible due to terminal/multiplexer limitations, the dashboard
  MUST provide at least one of:
  - a documented runtime toggle (config or keybinding) to temporarily disable mouse capture, or
  - a documented workflow for entering tmux copy-mode without losing the dashboard state.
  - ✅ **Implemented**: Press `F2` to toggle dashboard mouse capture on/off
    (off relinquishes mouse events back to tmux for scrollback + selection).
- ✅ **Implemented** (commit 8e2ca1658): Agent task panes now operate with tmux mouse mode
  disabled and without ratatui alternate screen. Raw PTY output is mirrored directly to stdout,
  enabling native terminal auto-scroll during text selection at viewport edges. This eliminates
  the need for tmux copy-mode for basic text selection workflows.
- Opening a task window from the dashboard SHOULD automatically suspend dashboard mouse input so
  tmux receives wheel/click control in the focused task pane/window.
- tmux task windows SHOULD enforce a consistent pane background style so blank rows do not render
  as black bands compared to rendered text rows.

### R6: Mouse interaction responsiveness

- Click hit-testing SHOULD feel responsive (no missed clicks for primary actions such as
  Info/Stop/Clear).

### R7: Default Codex task launch reliability

- Repeatedly launching tasks with the default Codex model SHOULD not fail intermittently due
  to model string selection or account/subscription detection.
- When a launch fails, the dashboard MUST surface an actionable error and allow retry.

### R8: Repository path selector clarity

The repository dialog is an instance of the [picker dialog](TUI-PRD.md#picker-dialog); its filter, keys, mouse and disabled items are the picker's (TPK-REQ1 to TPK-REQ5), and the requirements below are what it adds.

✅ **Implemented (core)** — the repository dialog as a picker instance (`repository_picker`) with fuzzy search, sort orders, and virtual scrolling.

- Repository selection MUST accept manually typed directory paths.
- While typing a filesystem path, the modal SHOULD show available child directories for the current path level.
- Temporary/stale path noise (for example under `/tmp`) SHOULD be filtered from default enumerated repository lists.
- ✅ **Implemented**: Fuzzy search across repository name, path, and remote URL (matching as TPK-REQ2 defines it). Sort orders: RecentFirst (default), Alphabetical, ByPath, ByRelevance.
- Pin-first sorting is implemented in metadata-backed selector paths; current dashboard integration
  uses the simple repository enumerator path where pin metadata is not yet surfaced.

### R9: Draft input + modal interaction hardening

- Multi-line task entry MUST work when terminals emit `Ctrl+J` instead of preserving `Shift+Enter`.
- Draft-only modal actions (repo/branch/model/launch options/toggle arena/launch) MUST NOT trigger while focus is on existing task cards.

### R10: Task state transitions and tmux cleanup hygiene

- Tasks MUST transition from `Running` to terminal card type (`Completed`/`Failed`/etc.) when terminal status events arrive.
- Tasks that emit login/reprompt-wait logs (or raw ACP `end_turn`) MUST transition to `Completed`
  so cards switch from `Stop` to `Clear` without requiring an error path.
- If event streams close unexpectedly without terminal status, tasks MUST move to a terminal state
  (current defensive fallback: `Completed` + `Clear`) instead of appearing indefinitely running.
- Stop action MUST send an interrupt (Ctrl+C) only; it must not hard-terminate sessions.
- Clear action MUST force-terminate task sessions/windows and remove the card.
- Removing a task MUST best-effort close the tmux panes of that task. At its end and when its last
  task is removed, a dashboard MUST best-effort close the task panes that it opened itself. At its
  start it MUST best-effort close those of a dashboard that has certainly ended, once no program
  runs in them. All others stay open: those of another running dashboard, those that no dashboard
  opened, those of tasks handed to a background daemon, and those whose dashboard `ah` cannot tell.
- The panes that `ah` opened beside one of these close with it, at the start only if no program runs
  in them. tmux ends a window with its last pane, and a session with its last window. A program runs
  in a pane until tmux shows the pane as dead: a shell that waits for input is a program too.
  ☐ _This item and the one above: decided 2026-12-27 by the principles council; not implemented yet._

### R11: Managers row and inbox navigation (☐ proposed 2026-10-21)

- A one-line row above the cards lists the live manager sessions — the fleet manager
  first, then each campaign manager — with alias, plan progress and state, as the
  WebUI [managers strip](WebUI-PRD.md#managers-strip). Enter on a manager opens its
  session; `a` attaches to it in a new multiplexer window
  (`ah session attach @<alias> --split none`).
- `keys:inbox-next` / `keys:inbox-prev` (`Alt+]` / `Alt+[`) walk the inbox order
  (Next / Prev) through the waiting items, focusing or following each item's session
  at its question, as the session TUI does
  ([Inbox-Prioritization.md → Navigation](Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell)).

### R12: Tree view of live work (☐ proposed 2026-10-23)

- A dashboard view toggle (`keys:toggle-tree-view`, `F5`) replaces the card grid
  with the tree of live work: managers, the fleet agents they started, their
  sub-sessions, and observed third-party sub-agents
  ([CLI/session.md → Observed sub-agents](CLI/session.md#observed-sub-agents)).
  Each row shows state and an inbox badge; Enter follows that session, per the
  session TUI's navigation order
  ([Agent-Activity-TUI-PRD.md → Inbox and progress in the status line](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line)).

<a id="r13-conversations-and-initiatives-head-the-tree--proposed-2026-11-18"></a>

### R13: Conversations and active branches head the tree (decided 2026-11-18 and 2026-11-19)

- The tree of R12 is ordered as the WebUI's home tree
  ([WebUI-PRD.md → WHOME-REQ2](WebUI-PRD.md#whome-req2-the-left-sidebar-is-a-tree-conversations-then-active-branches)):
  New Conversation, the Manager conversations (active, then settled and
  dimmed), then the active branches, each with every live session under it,
  expandable down to sub-sessions and sub-agents as R12 shows them; a row shows
  its state, its title and its sub-session count.
- The tree is the sessions sidebar of the manager window
  ([TUI-PRD.md → TWK-REQ4](TUI-PRD.md#twk-req4),
  [Home](TUI-PRD.md#home-the-conversation-layout)). Maximizing it
  (a double click on its button, or `keys:toggle-sidebar-fullscreen`, TWK-REQ7) reflows its rows into cards; this
  dashboard, the card grid of R1 with the managers row of R11, is a screen of
  its own opened by `keys:open-dashboard` (WHOME-REQ1, WHOME-REQ3).
- Enter on a conversation opens it in the manager window's centre; `keys:settle-conversation`
  settles or reopens it ([TUI-Keyboard-Shortcuts.md](TUI-Keyboard-Shortcuts.md)).

## Verification

See `TUI-Dashboard-UX.plan.org` for concrete, greppable tests and their passing/failing
status.
