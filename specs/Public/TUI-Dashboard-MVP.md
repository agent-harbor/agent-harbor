---
title: TUI Dashboard MVP
status: draft
last_updated: 2026-02-05
---

<!-- cspell:ignore xhigh -->

# TUI Dashboard MVP

## Summary

This document defines the minimum UX and default behaviors required for the
`ah tui dashboard` screen to be productive:

- A larger 2x2 task grid for readability and click targets
- A clear “needs follow-up prompt” (Ready) visual cue for paused tasks
- Human-meaningful task names on cards (no task-id in compact view)
- A strong default arena pairing: Codex GPT-5.2 (xhigh thinking) vs Claude Opus 4.5

Implementation tracking and verification live in `TUI-Dashboard-UX.status.org`.

## Goals

- Make it obvious when a task needs the next prompt.
- Make task cards readable and easy to click in typical 80x24 terminals.
- Ensure new tasks start with a sensible “best models” default combination.

## Non-goals

- “Merge” (third-agent) arena mode.
- A fully user-configurable dashboard grid (beyond the fixed 2x2 MVP).
- Solving every terminal/multiplexer mouse quirk in every emulator (a documented
  toggle/workaround is acceptable for MVP).

## Requirements

### R1: 2x2 grid with larger cards

- Existing tasks render as a grid capped at 2 columns × 2 rows (max 4 visible cards).
- Card geometry MUST increase click targets and readability relative to the previous layout.
- If more than 4 tasks exist, scrolling MUST move by row and keep selection stable.

### R2: “Needs follow-up prompt” visual cue

- A task that is paused and awaiting the next user prompt MUST be visually distinct from
  running and completed tasks.
- The cue MUST be visible without opening a details modal.
- Recommended cue: bell icon + accent border/background highlight.

### R3: Task names (no task-id on compact cards)

- Compact task cards MUST NOT show the task id.
- The card title SHOULD derive from the first non-empty line of the task’s activity/prompt.
- Arena and multi-agent tasks MAY add a lightweight prefix to the title to aid scanning.

### R4: Default arena model pairing

- The new draft card defaults to arena mode enabled.
- Default primary model (Codex):
  - model id: `gpt-5.2-codex/xhigh`
  - display name: “GPT-5.2 Codex (xhigh thinking)”
- Default opponent model (Claude):
  - model id: `opus`
  - display name: “Claude Opus 4.5”
- If the exact default models are unavailable in the local catalog, the UI SHOULD fall back
  to the best available model within the same provider family.

### R5: tmux ergonomics (scrollback and selection)

- Users MUST be able to access tmux scrollback and copy-mode selection while using the
  dashboard.
- If perfect interop is not possible due to terminal/multiplexer limitations, the dashboard
  MUST provide at least one of:
  - a documented runtime toggle (config or keybinding) to temporarily disable mouse capture, or
  - a documented workflow for entering tmux copy-mode without losing the dashboard state.

### R6: Mouse interaction responsiveness

- Click hit-testing SHOULD feel responsive (no missed clicks for primary actions such as
  Info/Stop/Clear).

### R7: Default Codex task launch reliability

- Repeatedly launching tasks with the default Codex model SHOULD not fail intermittently due
  to model string selection or account/subscription detection.
- When a launch fails, the dashboard MUST surface an actionable error and allow retry.

## Verification

See `TUI-Dashboard-UX.status.org` for concrete, greppable tests and their passing/failing
status.
