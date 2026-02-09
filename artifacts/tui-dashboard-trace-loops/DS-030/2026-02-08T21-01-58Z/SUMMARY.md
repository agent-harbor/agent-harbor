# DS-030 Trace Summary

- test_name: ds_030_trace_bundle_2026_02_08
- Scenario: Claude Opus 4.6 appears in defaults/fallback labeling.
- Trace source:
  - `arena_opponent_prefers_claude_opus_when_available` (target: `arena_opponent_defaults_tests`)
  - `test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes` (target: `dashboard_defaults_tests`)
  - `arena_opponent_prefers_gpt_5_2_codex_for_claude_primary` (target: `arena_opponent_defaults_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-030/2026-02-08T21-01-58Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted dashboard/model loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: default-sanitization mutation remains stable.
- Mutation 2: opponent fallback pairing mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
