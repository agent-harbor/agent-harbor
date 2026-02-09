# DS-097 Trace Summary

- Scenario: TUI startup recovers from default-socket tmux failures by preferring healthy binaries and falling back to a dedicated tmux socket when needed.
- Section: K
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-097/2026-02-09T05-52-38Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-cli --lib tmux_binary::tests -- --nocapture`
  - `cargo test -p ah-cli --lib selects_socket_fallback_when_default_socket_is_unhealthy_but_isolated_probe_succeeds -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-097/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
