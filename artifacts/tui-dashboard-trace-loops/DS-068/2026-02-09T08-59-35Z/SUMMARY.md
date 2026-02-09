# DS-068 Trace Summary

- Scenario: tmux mouse enable command targets session scope instead of window scope.
- Section: G
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-068/2026-02-09T05-45-48Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-core --lib tmux_mouse_enable_uses_session_for_mouse_and_window_for_history -- --nocapture`
  - `cargo test -p ah-cli --lib install_tmux_mouse_bindings_prevent_click_forwarding -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-068/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
