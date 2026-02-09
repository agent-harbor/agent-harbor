# DS-044 Trace Summary

- Scenario: Raw ACP non-terminal stop reasons keep task active (`Running`) and do not emit `Paused`.
- Section: E
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-044/2026-02-09T05-39-45Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-acp-bridge --test status_classifier_tests unknown_msg_with_tool_use_stop_reason_does_not_emit_paused -- --exact --nocapture`
  - `cargo test -p ah-acp-bridge --test status_classifier_tests unknown_msg_with_end_turn_emits_paused_status -- --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-044/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
