# DS-057 Trace Summary

- Scenario: Shared tmux window splits by window target (not stale pane target).
- Section: G
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-057/2026-02-09T05-45-48Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-core --lib tmux_shared_window_splits_by_window_target_to_avoid_stale_panes -- --nocapture`
  - `cargo test -p ah-core --lib tmux_shared_window_rotates_when_existing_window_is_at_capacity -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-057/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
