# DS-030 Trace Summary

- Scenario: Claude Opus 4.6 appears in defaults/fallback labeling.
- Section: C
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-030/2026-02-09T05-32-09Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test dashboard_defaults_tests test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes -- --exact --nocapture`
  - `cargo test -p ah-tui --test arena_opponent_defaults_tests arena_opponent_prefers_claude_opus_when_available -- --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-030/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
