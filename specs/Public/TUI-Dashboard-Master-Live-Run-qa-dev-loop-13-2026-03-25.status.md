# TUI Dashboard Live Run `qa-dev-loop-13` 2026-03-25

Scope: attached live-dashboard verification against named instance `qa-dev-loop-13` on branch `live-qa-contract-probe`.

Primary evidence bundle:

- `logs/tui-dashboard-master-live-qa-dev-loop-13-20260325T063256Z/`

Exact runner command:

```bash
./scripts/qa-dashboard-live.sh \
  --attach-name qa-dev-loop-13 \
  --agent both \
  --iterations 1 \
  --skip-build \
  --skip-scenario DS-065 \
  --skip-scenario DS-092 \
  --skip-scenario DS-109 \
  --skip-scenario DS-140 \
  --skip-scenario DS-147 \
  --skip-scenario DS-148 \
  --skip-scenario DS-149 \
  --skip-scenario DS-247
```

## Scope Note

This pass kept the live dashboard running in place so it could be observed and recorded end to end through tmux while the runner attached to the existing named instance.

The current attached live runner exercises the direct-live dashboard/agent-pane scenario set that it has explicit automation for. It does not yet execute every scenario entry in the expanded textual master list one-by-one as separate live probes. This report therefore covers the attached live campaign currently implemented in `scripts/qa-dashboard-live.sh`.

## Result

- `PASS=88`
- `FAIL=0`
- `SKIP=8`
- `Total recorded checks=96`

The attached live run completed with no product failures in the exercised set.

## Skips

- `DS-022` skipped in both provider runs.
  - Reason: attached live dashboards retain persisted agent selection, so the fresh-user default-selection contract is not verifiable in this mode.
- `DS-065` skipped in both provider runs by request.
- `DS-092` skipped in both provider runs by request.
- `DS-109` skipped in both provider runs by request.

Scenarios from the explicit skip list that are not currently part of this attached live runner's exercised section set remain unevaluated in this pass:

- `DS-140`
- `DS-147`
- `DS-148`
- `DS-149`
- `DS-247`

## Key Outcomes

- Named attached live driving stayed stable across both `Codex` and `Claude`.
- Repository and branch selector flows passed live against the existing dashboard.
- Task lifecycle, stop/clear, tmux window creation, open/return, session viewer, and large-paste paths all passed live in the exercised set.
- The `DS-092` skip contract now works correctly without suppressing `DS-098` or `DS-093`.

## Fixes Behind This Pass

- `TmuxMultiplexer::default()` now prefers the current tmux session name on the named socket instead of falling back to `ah`, which fixed attached named-dashboard routing for live automation.
- The live attached runner now resolves modal state and repository suggestions through control-socket inspection instead of brittle pane scraping.
- Section `L` now honors `--skip-scenario DS-092` while still executing the surrounding reprompt-status checks.

## Verification

- Live attached dashboard run on `qa-dev-loop-13`: green for the exercised set
- `just test-rust-single test_tmux_multiplexer_default_prefers_current_tmux_session_name`
- `just test-rust-single test_tmux_multiplexer_creation`
- `just test-rust-single repository_selector_specialized_model_shows_directory_suggestions_for_path_prefix`
- `just test-rust-single repository_selector_specialized_enter_accepts_directory_suggestion`
- `just test-rust-single repository_selector_specialized_mouse_accepts_directory_suggestion`
- `just test-rust-single repository_selector_specialized_missing_path_shows_error`
- `just test-rust-single clear_dashboard_mouse_handoff_suspension_clears_stale_status_message`
- `just lint-rust`
- `prek run`
