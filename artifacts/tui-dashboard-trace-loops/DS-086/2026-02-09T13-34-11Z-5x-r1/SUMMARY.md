# DS-086 Round-1 Trace Summary

- Scenario: Dashboard scrolling and tmux scrollback handoff remain enabled by default in dashboard workflows.
- Section: K
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
