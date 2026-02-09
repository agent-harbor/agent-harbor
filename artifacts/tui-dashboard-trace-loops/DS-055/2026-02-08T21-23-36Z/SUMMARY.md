# DS-055 Trace Summary

- test_name: ds_055_trace_bundle_2026_02_08
- Scenario: Local stop is interrupt-only (Ctrl+C) with no kill escalation.
- Trace source:
  - `stop_task_sends_interrupt_only` (package: `ah-core`, target: `lib`)
  - `clear_task_sends_terminate_then_kill` (package: `ah-core`, target: `lib`)
  - `pty_classifier_login_prompt_marks_paused` (package: `ah-core`, target: `lib`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-055/2026-02-08T21-23-36Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted stop/clear semantics loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: clear terminate/kill escalation mutation remains stable.
- Mutation 2: login classifier mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
