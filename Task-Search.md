# Task Search (Dashboard TUI)

## Summary

Adds a task search palette that filters dashboard task cards by title, repo, model, and status. The palette is opened with `/` when no modal is active and the New Task textarea is not focused. Filtering is live and case-insensitive.

## Behavior

- `/` opens the Task Search palette (only when no modal is active, and not typing in New Task).
- Typing filters tasks in real time by:
  - Task title
  - Repo
  - Model display name
  - Status labels (e.g., running, idle/paused, completed, failed)
- `Esc` while the palette is open closes it and keeps the filter.
- `Esc` again (with the palette closed) clears the filter.
- The task grid uses the filtered task list for layout, navigation, and hit-testing.

## Visuals

The palette is centered, matches existing modal styling, and shows a count of filtered vs total tasks.

## Key Files

- `crates/ah-tui/src/view_model/dashboard_model.rs`
- `crates/ah-tui/src/view_model/agents_selector_model.rs`
- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/view/modals.rs`
- `crates/ah-tui/src/view_model/mod.rs`

## Build

```
cargo build -p ah-cli
```
