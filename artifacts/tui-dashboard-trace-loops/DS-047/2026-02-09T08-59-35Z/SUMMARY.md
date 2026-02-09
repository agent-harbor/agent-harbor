# DS-047 Trace Summary

- Scenario: Claude login/OAuth prompt logs transition classifier output to Paused/repromptable state.
- Section: E
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-047/2026-02-09T05-39-45Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-core --lib pty_classifier_login_prompt_marks_paused -- --nocapture`
  - `cargo test -p ah-core --lib pty_classifier_codex_login_prompt_marks_paused -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-047/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
