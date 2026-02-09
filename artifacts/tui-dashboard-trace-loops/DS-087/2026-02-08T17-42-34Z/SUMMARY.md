# DS-087 Trace Summary

- test_name: ds_087_trace_bundle_2026_02_08
- Scenario: In live Codex/Claude panes, `Tab`/`Shift+Tab` are forwarded to the agent PTY (prompt queue behavior).
- Trace source:
  - `session_viewer_model_tests::live_recording_tab_passes_through_to_agent`
  - `session_viewer_model_tests::live_recording_shift_tab_passes_through_to_agent`
  - `session_viewer_model_tests::session_review_arrow_keys_are_claimed`
- Command log: `artifacts/tui-dashboard-trace-loops/DS-087/2026-02-08T17-42-34Z/command-output.log`
- Result: PASS

## Assessment

- In LiveRecording mode, `Tab` and `Shift+Tab` are not claimed by session viewer key-resolution, so they pass through to agent PTY.
- Mutation check confirms this passthrough does not leak into SessionReview mode, where navigation keys remain claimed locally.

## Fuzz/Mutation Coverage

- Mutation 1: Inverse mode assertion (`SessionReview`) to ensure passthrough is mode-gated.
