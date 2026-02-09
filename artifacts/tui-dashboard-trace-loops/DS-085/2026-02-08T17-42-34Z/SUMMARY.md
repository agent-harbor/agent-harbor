# DS-085 Trace Summary

- test_name: ds_085_trace_bundle_2026_02_08
- Scenario: Live agent panes support default scrolling behavior (mouse wheel + PageUp/PageDown/Home/End) in LiveRecording mode.
- Trace source:
  - `session_viewer_model_tests::test_mouse_scrolling`
  - `session_viewer_model_tests::test_scrolling_operations`
  - `session_viewer_model_tests::live_recording_scroll_keys_still_claimed`
- Command log: `artifacts/tui-dashboard-trace-loops/DS-085/2026-02-08T17-42-34Z/command-output.log`
- Result: PASS

## Assessment

- Mouse-wheel scrolling in live recording disables auto-follow when scrolling up and re-enables auto-follow at bottom.
- Keyboard scroll commands (`Ctrl+Home`, `Ctrl+End`, `PageUp`, `PageDown`) move terminal viewport as expected.
- In LiveRecording mode, scroll keys remain claimed by session viewer, preserving terminal scroll behavior.

## Fuzz/Mutation Coverage

- Mutation 1: Mixed mouse-wheel and keyboard scroll paths over oversized terminal history.
- Mutation 2: LiveRecording key-resolution assertions for scroll keys under PTY passthrough constraints.
