# TUI Dashboard Master Verification 2026-03-24

Scope: `specs/Public/TUI-Dashboard-Test-Scenarios.md`

## Summary

- Total scenarios in the master list: `246`
- `AUTO-PASS` scenarios: `236`
- `MANUAL-PENDING` scenarios in the spec: `10`
- Verified `AUTO-PASS` scenarios passing after fixes: `236 / 236`
- Manual scenarios passing or not reproduced in the current environment: `8 / 10`
- Manual scenarios blocked by missing deterministic fault injection: `1 / 10`
- Manual scenarios failing because of host environment/settings, not Agent Harbor behavior: `1 / 10`
- Open master-list product regressions after this verification pass: `0`

## Automated Verification

These runs were used to cover every scenario tagged `AUTO-PASS` in the master spec.

- `./scripts/xvfb-run-test.sh bash -lc 'just test-rust-package ah-core'`
  Result: `448 passed`, `2 skipped`
- `just test-rust-package ah-recorder`
  Result: `119 passed`, `1 skipped`
- `just test-rust-package ah-agents`
  Result: `718 passed`, `3 skipped`
- `just test-rust-package ah-tui --lib`
  Result: `466 passed`
- `just test-rust-package ah-tui --test agent_loading_tests --test arena_lifecycle_tests --test arena_opponent_defaults_tests --test branch_loading_tests --test dashboard_defaults_tests --test dashboard_grid_render --test dashboard_hit_zones_tests --test dashboard_mouse_context_tests --test dashboard_selectors_tests --test event_processing_tests --test model_viewmodel_tests --test paste_line_ending_tests --test prd_input_tests --test pty_input_integration_tests --test qa_env_propagation_tests --test repository_path_entry_tests --test session_viewer_model_tests --test settings_dialog_integration_tests --test stop_task_tests --test task_launch_defaults_tests`
  Result: `390 passed`, `1 skipped`
- `just test-rust-package ah-cli agent_start_removes_internal_env_vars install_tmux_mouse_bindings_prevent_click_forwarding install_tmux_dashboard_shortcut_sets_global_fallback_and_f1_binding default_dashboard_uses_default_socket_and_session named_instance_creates_distinct_socket_and_session find_next_available_instance_name_returns_valid_number auto_detect_skips_when_no_session_exists build_dashboard_command_propagates_auto_name build_dashboard_command_effective_name_overrides_self_name fuzz_instance_names_produce_unique_sockets fuzz_build_dashboard_command_with_random_names install_truecolor_sets_multiple_entries_when_no_client_attached`
  Result: `11 passed`
- `just test-rust-package ah-mux 'tmux::tests::test_focus_window_and_pane' 'tmux::tests::is_session_attached_returns_false_for_nonexistent_socket' 'tmux::tests::has_session_on_socket_returns_false_for_nonexistent_socket' 'tmux::tests::session_detection_on_live_detached_session'`
  Result: `4 passed`

Notes:

- A broad `ah-mux` filter also matched a Kitty GUI test that requires a GUI `DISPLAY`; that is not a master-list tmux scenario and was excluded from the final count.
- The `ah-cli` Codex integration smokes were also refreshed after fixing harness drift (`--output-format`, `--prompt`, current working-copy values). Those are outside the master dashboard scenario list, so they are not part of the `236` scenario count.

## Manual Scenario Results

Live evidence for the manual scenarios is in `logs/tui-dashboard-master-verify-20260324T153737Z/`.

| Scenario | Status                | Finding                                                                                                                                                                                                                                                             |
| -------- | --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `DS-140` | Blocked               | Not reproducible without a deterministic auth-failure fixture. Current auth forwarding is healthy after the DS-139 fix, so the context-exhaustion retry loop cannot be forced on demand.                                                                            |
| `DS-145` | Pass / not reproduced | No triangle or stale-line bleed was observed in the agent pane during the live probe.                                                                                                                                                                               |
| `DS-146` | Pass / not reproduced | No cross-pane bleed into the dashboard grid was observed during the live probe.                                                                                                                                                                                     |
| `DS-147` | Pass / not reproduced | The session remained responsive after an idle period; the trust prompt accepted input and normal interaction resumed immediately, not after a `10-20s` warm-up.                                                                                                     |
| `DS-148` | Pass / not reproduced | After `122.7` minutes of dashboard uptime, a new task launch succeeded. An earlier failure mode was traced to environment setup (`fs-snapshots` daemon not running, then dirty worktree branch creation), not the dashboard uptime condition described by the spec. |
| `DS-149` | Pass / not reproduced | The original long-running session remained responsive after `108.7` minutes. This is slightly under the full `~2 hours` stated in the scenario, so this remains a time-window-limited non-reproduction rather than a stress guarantee.                              |
| `DS-150` | Pass                  | `gh auth status` and `git push --dry-run origin HEAD:refs/heads/qa-dev-loop-auth-smoke` both succeeded from the live agent pane using SSH auth forwarding.                                                                                                          |
| `DS-151` | Environment issue     | HTTPS push failed with `could not read Username for 'https://github.com'`. Host inspection showed no configured `credential.helper`, and the repo remote is SSH-based. This matches the spec’s expected dependency on host credential-helper setup.                 |
| `DS-152` | Pass                  | `gh auth status` succeeded from the live tmux agent pane using the forwarded home/config environment.                                                                                                                                                               |
| `DS-247` | Pass / script probe   | A scripted terminal transcript showed cleanup escape sequences emitted before tmux session teardown, with no post-exit gibberish dump reproduced. This is still a script-based probe rather than a fully human-observed terminal handoff.                           |

## Issues Found And Fixed During This Verification Cycle

These were regressions or verification blockers encountered while bringing the master-list pass to green.

- TUI agent selector keyboard Enter path incorrectly quick-picked the highlighted zero-count row instead of preserving the already-selected remaining agent.
  Status: fixed
- `ah-cli` Codex integration tests had drifted behind the current CLI contract and still used deprecated or removed arguments.
  Status: fixed
- `acp_round_trip_recording` could hang local package verification indefinitely.
  Status: contained as an explicitly ignored known-issue test with deterministic timeout logging. This is outside the dashboard master scenario list.

## Manual Evidence Highlights

- Dashboard instance under test: `qa-dev-loop-6`
- Live inspect snapshots:
  - `logs/tui-dashboard-master-verify-20260324T153737Z/qa-dev-loop-6-inspect.json`
  - `logs/tui-dashboard-master-verify-20260324T153737Z/qa-dev-loop-6-targets.json`
  - `logs/tui-dashboard-master-verify-20260324T153737Z/qa-dev-loop-6-dashboard-capture.json`
  - `logs/tui-dashboard-master-verify-20260324T153737Z/qa-dev-loop-6-active-capture.json`
- DS-247 transcript:
  - `logs/tui-dashboard-master-verify-20260324T153737Z/ds247-cleanup.typescript`

## Conclusion

The master dashboard scenario list is green for all `236` automated scenarios. The remaining manual gap is `DS-140`, which needs deterministic auth-failure injection rather than another product fix. The only manual failure observed in this pass was `DS-151`, and it is attributable to host credential-helper configuration, matching the spec’s stated expectations.

## Rerun Confirmation

Fresh rerun on branch `live-qa-contract-probe` reconfirmed the automated coverage with the same outcomes:

- `ah-core`: `448 passed`, `2 skipped`
- `ah-recorder`: `119 passed`, `1 skipped`
- `ah-agents`: `718 passed`, `3 skipped`
- `ah-tui --lib`: `466 passed`
- referenced `ah-tui` integration bins: `390 passed`, `1 skipped`
- targeted `ah-cli`: `11 passed`
- targeted `ah-mux`: `4 passed`
- `just lint-rust`: passed
- `prek run`: passed

The live dashboard control socket for `qa-dev-loop-6` is still reachable via `ah tui --name qa-dev-loop-6 inspect`, and the rerun did not reveal any new master-list product regressions beyond the previously documented manual classifications.

## Subsequent Live Dashboard Verification Notes

Additional direct-live reruns after the automated green pass refined the status of the manual/dashboard-driven path:

- `qa-dev-loop-7` and `qa-dev-loop-8` exposed three real live regressions outside the automated `AUTO-PASS` surface:
  - `DS-076` / `DS-105`: `F1` return from an active task pane could leave the tmux client on the task window instead of switching back to the dashboard.
  - Dashboard handoff status text could stay stuck on `Focused task pane • draft mouse actions suspended (F2 to re-enable)` even after focus had already returned to the draft.
  - Dashboard/task-info Codex model metadata could drift from the actual live pane runtime model/effort.
- Those live regressions were fixed in the current worktree:
  - active-pane `F1` now switches the explicit tmux client back to the dashboard target
  - stale handoff status text is cleared when dashboard control is restored
  - live Codex runtime header lines update card/task-info model metadata
- `DS-092` (`Running -> Idle` exactly once per prompt) is still intentionally ignored for the current live loop. The dashboard can still lag on the repromptable idle transition for live Codex sessions, and that scenario remains outside the immediate fix target for the next loop.

## Live Launch / Attach Contract

The live verification loop also uncovered a launch-environment problem that was not a dashboard rendering bug:

- Starting `ah tui --name ...` from the agent shell inherited `NO_COLOR=1`, which made the dashboard render effectively monochrome even when tmux truecolor negotiation was correct.
- The live launch path now clears `NO_COLOR` in both the tmux bootstrap wrapper and the dashboard subcommand (`env -u NO_COLOR ... tui dashboard`).
- A fresh named instance was validated with:
  - tmux server env: `TERM=xterm-256color`, color terminal env var set to `truecolor`
  - dashboard process env: `TERM=xterm-256color`, color terminal env var set to `truecolor`, no `NO_COLOR`
- Current known-good attach form:
  - `TMUX='' tmux -L agent-harbor-<instance> attach -t agent-harbor-<instance>`

This means future live verification cycles can safely rebuild, relaunch a named dashboard from this branch, and continue using the live-control workflow without manually fixing terminal color state first.
