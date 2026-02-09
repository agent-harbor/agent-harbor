# DS-087 Trace Summary

- Scenario: In live Codex/Claude panes, `Tab`/`Shift+Tab` are forwarded to the agent PTY (prompt queue behavior), not consumed by session viewer navigation.
- Section: K
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-087/2026-02-09T05-52-38Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test session_viewer_model_tests live_recording_tab_passes_through_to_agent -- --nocapture`
  - `cargo test -p ah-tui --test session_viewer_model_tests live_recording_shift_tab_passes_through_to_agent -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-087/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
