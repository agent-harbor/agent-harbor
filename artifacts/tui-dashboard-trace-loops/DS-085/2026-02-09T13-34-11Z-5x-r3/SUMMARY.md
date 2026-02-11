# DS-085 Round-3 Trace Summary

- Scenario: Live agent panes support default scrolling behavior (mouse wheel + PageUp/PageDown/Home/End) in LiveRecording mode.
- Section: K
- Fuzz round: 3
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=3`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
