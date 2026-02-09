# DS-043 Trace Summary

- test_name: ds_043_trace_bundle_2026_02_08
- Scenario: Raw ACP end_turn emits idle (Paused) status for reprompt handling.
- Trace source:
  - `unknown_msg_with_end_turn_emits_paused_status` (package: `ah-acp-bridge`, target: `test/status_classifier_tests`)
  - `unknown_msg_with_tool_use_stop_reason_does_not_emit_paused` (package: `ah-acp-bridge`, target: `test/status_classifier_tests`)
  - `pty_classifier_login_prompt_marks_paused` (package: `ah-core`, target: `lib`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-043/2026-02-08T21-16-04Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted lifecycle/status loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: raw non-terminal stop-reason mutation remains stable.
- Mutation 2: claude login classifier mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
