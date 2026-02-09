# DS-023 Trace Summary

- test_name: ds_023_trace_bundle_2026_02_08
- Scenario: Default draft sanitizes cross-provider defaults and effort suffixes.
- Trace source:
  - `test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes` (target: `dashboard_defaults_tests`)
  - `test_dashboard_default_draft_is_single_codex` (target: `dashboard_defaults_tests`)
  - `arena_opponent_selection_rejects_same_provider_as_primary` (target: `arena_opponent_defaults_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-023/2026-02-08T21-01-58Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted dashboard/model loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: single-codex default mutation remains stable.
- Mutation 2: cross-provider-rejection mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
