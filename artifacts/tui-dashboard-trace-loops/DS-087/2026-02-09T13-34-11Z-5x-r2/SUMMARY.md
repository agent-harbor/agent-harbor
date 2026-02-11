# DS-087 Round-2 Trace Summary

- Scenario: In live Codex/Claude panes, `Tab`/`Shift+Tab` are forwarded to the agent PTY (prompt queue behavior), not consumed by session viewer navigation.
- Section: K
- Fuzz round: 2
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 AH_QA_FUZZ_ROUND=2`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
