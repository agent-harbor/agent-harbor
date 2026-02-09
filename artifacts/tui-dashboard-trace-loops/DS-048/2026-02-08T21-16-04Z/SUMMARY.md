# DS-048 Trace Summary

- test_name: ds_048_trace_bundle_2026_02_08
- Scenario: Codex login prompt logs transition classifier output to Paused/repromptable state.
- Trace source:
  - `pty_classifier_codex_login_prompt_marks_paused` (package: `ah-core`, target: `lib`)
  - `pty_classifier_login_prompt_marks_paused` (package: `ah-core`, target: `lib`)
  - `unknown_msg_with_tool_use_stop_reason_does_not_emit_paused` (package: `ah-acp-bridge`, target: `test/status_classifier_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-048/2026-02-08T21-16-04Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted lifecycle/status loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: claude login classifier mutation remains stable.
- Mutation 2: raw non-terminal stop-reason mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
