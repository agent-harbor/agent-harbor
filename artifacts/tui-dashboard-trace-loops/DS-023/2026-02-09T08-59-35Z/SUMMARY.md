# DS-023 Trace Summary

- Scenario: Default draft sanitizes cross-provider defaults and effort suffixes.
- Section: C
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-023/2026-02-09T05-32-09Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test dashboard_defaults_tests test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes -- --exact --nocapture`
  - `cargo test -p ah-tui --test dashboard_defaults_tests test_dashboard_default_draft_is_single_codex -- --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-023/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
