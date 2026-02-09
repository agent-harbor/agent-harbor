# DS-021 Trace Summary

- Scenario: Title summary strips markdown/list prefixes before scoring.
- Live dashboard baseline:
  - `STACKABLE_PROPAGATION_HOOKS=0 cargo test -p ah-tui --test scenario_render test_tui_initial_screen_golden -- --ignored --exact --nocapture`
  - `STACKABLE_PROPAGATION_HOOKS=0 cargo test -p ah-tui --test scenario_render test_tui_interaction_scenario -- --ignored --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-021/2026-02-09T05-28-47Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- Mutation command executed successfully:
  - `cargo test -p ah-tui --lib test_summarize_description_prefers_actionable_sentence_over_meta_sentence -- --nocapture`

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlock affecting ah-tui integration test binaries in this environment.
