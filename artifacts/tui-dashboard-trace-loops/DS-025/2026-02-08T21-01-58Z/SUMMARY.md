# DS-025 Trace Summary

- test_name: ds_025_trace_bundle_2026_02_08
- Scenario: Arena opponent defaults prefer GPT-5.2 Codex for Claude primary.
- Trace source:
  - `arena_opponent_prefers_gpt_5_2_codex_for_claude_primary` (target: `arena_opponent_defaults_tests`)
  - `arena_opponent_prefers_claude_opus_when_available` (target: `arena_opponent_defaults_tests`)
  - `arena_opponent_selection_rejects_same_provider_as_primary` (target: `arena_opponent_defaults_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-025/2026-02-08T21-01-58Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted dashboard/model loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: codex-primary opposite default mutation remains stable.
- Mutation 2: same-provider rejection mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
