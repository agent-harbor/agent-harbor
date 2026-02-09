# DS-056 Trace Summary

- test_name: ds_056_trace_bundle_2026_02_08
- Scenario: Local clear sends SIGTERM then SIGKILL escalation.
- Trace source:
  - `clear_task_sends_terminate_then_kill` (package: `ah-core`, target: `lib`)
  - `stop_task_sends_interrupt_only` (package: `ah-core`, target: `lib`)
  - `pty_classifier_codex_login_prompt_marks_paused` (package: `ah-core`, target: `lib`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-056/2026-02-08T21-23-36Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted stop/clear semantics loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: interrupt-only stop mutation remains stable.
- Mutation 2: codex login classifier mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
