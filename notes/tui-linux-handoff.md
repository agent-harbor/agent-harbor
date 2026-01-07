# TUI Linux Handoff (tmux workflow)

**Last Updated**: January 7, 2026  
**Branch**: `tui-linux-dashboard`  
**Tests**: `just test-rust`, `just lint-rust`, `just ci-lint` green on this branch

## Current tmux UX (intended)

- Dashboard runs in its own tmux window named `agent-harbor`.
- All launched tasks run in a shared `ah-tasks` tmux window:
  - Each task session is a tmux pane.
  - Multi-agent tasks add more panes in the same window.
- `F1` jumps back to the dashboard window.
- From the dashboard, focusing a task selects the matching tmux pane (pane titles are tagged
  `ah-task-<task_id>`).
- Stop buttons send Ctrl-C into the recorder PTY; failures are surfaced in the dashboard status bar.

## Implementation notes

### PATH injection (fixes "os error 2")

- `ah-mux-core`: `WindowOptions`/`CommandOptions` support per-pane env injection.
- `ah-mux` tmux backend uses `-e KEY=VALUE` on `new-window` / `split-window`.
- `ah-tui-multiplexer`: threads env through `LayoutConfig` into all pane operations.
- `ah-core`: captures `PATH` and injects it into task layouts.
- `ah-cli`: injects `PATH` when creating the initial tmux dashboard window.

### Blank-line background fix (BCE / TERM)

- Symptom: in some tmux panes (notably Codex), fully blank lines render with a black background
  while adjacent text lines are grey.
- Hypothesis: some TUIs depend on background-color erase (BCE) semantics, but tmux panes default
  to `TERM=tmux-256color` which may not advertise BCE.
- Mitigation: when launching agents in tmux, wrap the command with
  `env TERM=screen-256color-bce ...` (only if that TERM entry exists).
- Code: `crates/ah-core/src/local_task_manager.rs`

### tmux windowing

- `GenericLocalTaskManager` uses a shared `ah-tasks` window for tmux (never splits the dashboard
  window).
- Best-effort disables tmux automatic renaming for both dashboard and tasks windows.
- Pane titles are set via `tmux select-pane -T` to make refocus reliable.

## Operator tips

- Switch between agent panes with normal tmux keys: `prefix o`, `prefix <arrow>`, `prefix ;`,
  `prefix q`.
- Don’t use `EscEsc` as “back to dashboard” (it exits the dashboard TUI); use `F1`.

## Quick verification

```bash
tmux list-windows -a -F "#S:#I:#W" | rg 'agent-harbor|ah-tasks'
tmux list-panes -a -F "#{pane_id}\t#{session_name}:#{window_index}\t#{pane_title}\t#{pane_start_command}" | rg 'ah-task-'
```

## Key files

- `crates/ah-cli/src/tui.rs`
- `crates/ah-core/src/local_task_manager.rs`
- `crates/ah-tui/src/view_model/agents_selector_model.rs`
- `crates/ah-mux-core/src/lib.rs`
- `crates/ah-mux/src/tmux.rs`
- `crates/ah-tui-multiplexer/src/lib.rs`
