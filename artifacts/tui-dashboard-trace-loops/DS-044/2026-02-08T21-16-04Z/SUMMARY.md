# DS-044 Trace Summary

- test_name: ds_044_trace_bundle_2026_02_08
- Scenario: Raw ACP non-terminal stop reasons keep task active (Running) and do not emit Paused.
- Trace source:
  - `unknown_msg_with_tool_use_stop_reason_does_not_emit_paused` (package: `ah-acp-bridge`, target: `test/status_classifier_tests`)
  - `unknown_msg_with_end_turn_emits_paused_status` (package: `ah-acp-bridge`, target: `test/status_classifier_tests`)
  - `pty_classifier_codex_login_prompt_marks_paused` (package: `ah-core`, target: `lib`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-044/2026-02-08T21-16-04Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted lifecycle/status loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: raw end_turn paused mutation remains stable.
- Mutation 2: codex login classifier mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
