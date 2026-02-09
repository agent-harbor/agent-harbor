# DS-094 Trace Summary

- test_name: ds_094_trace_bundle_2026_02_08
- Scenario: Enter/focus task window from dashboard and return-path compatibility (F1 binding covered separately).
- Trace source: `task_window_focus_keyboard_tests::enter_on_existing_task_focuses_task_window_like_open_button`
- Command: `just test-rust-package ah-tui --test task_window_focus_keyboard_tests enter_on_existing_task_focuses_task_window_like_open_button`
- Result: PASS

## Assessment

- Keyboard `Enter` on selected existing task card triggers tmux handoff commands.
- Raw tmux trace confirms expected focus path:
  - `list-windows -a -F #S:#I:#W`
  - `switch-client -t sess`
  - `select-window -t sess:0`
  - `select-pane -t %7`
- ViewModel assertions confirm no error state, focus retained on selected card, and dashboard mouse handoff suspension activated.

## Fuzz/Mutation Coverage

- Uses fake tmux command surface with window and pane lookup tags.
- Exercises same focus path as Open button but via keyboard `Enter` activation.
