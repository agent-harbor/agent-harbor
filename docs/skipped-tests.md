# Skipped Tests Inventory

55 tests currently have `#[ignore]` and are skipped in the regular test suite.

## Already un-ignored (passing in regular suite)

These were un-ignored in recent commits:

- `test_workspace_sandbox_bubblewrap` — bubblewrap available in Nix dev shell
- `test_workspace_sandbox_firejail` — firejail available in Nix dev shell
- `test_workspace_devcontainer` — Docker available in Nix dev shell
- 60+ kitty/wezterm mux tests — un-ignored after fixing window_id/tab_id confusion

## Infrastructure not available on this machine (11 tests)

### Requires special filesystems (3 tests)

| Test                            | File                                                                     | Ignore reason                                                         | What's missing                               |
| ------------------------------- | ------------------------------------------------------------------------ | --------------------------------------------------------------------- | -------------------------------------------- |
| `test_workspace_overlay`        | `tests/e2e-tests/acp-client-runs-scenario/tests/rest_workspace_modes.rs` | "Requires fuse-overlayfs which is not available in the Nix dev shell" | `fuse-overlayfs` binary not in Nix flake     |
| `test_workspace_btrfs_snapshot` | same                                                                     | "Requires Btrfs - run with --ignored"                                 | `AH_TEST_BTRFS_PATH` env var not configured  |
| `test_workspace_zfs_snapshot`   | same                                                                     | "Requires ZFS - run with --ignored"                                   | ZFS pool operations need elevated privileges |

### Requires AgentFS FUSE daemon (4 tests)

| Test                        | File                                                            | Ignore reason                                                       | What's missing                             |
| --------------------------- | --------------------------------------------------------------- | ------------------------------------------------------------------- | ------------------------------------------ |
| `prop_branch_isolation`     | `crates/agentfs-concurrency-stress-tests/src/proptest_tests.rs` | "Requires running AgentFS daemon — times out in regular test suite" | Proptest fork crashes under nextest + FUSE |
| `prop_deterministic_replay` | same                                                            | same                                                                | same                                       |
| `prop_no_data_corruption`   | same                                                            | same                                                                | same                                       |
| `prop_no_deadlocks`         | same                                                            | same                                                                | same                                       |

### Requires real LLM agents / API access (4 tests)

| Test                                  | File                                                                        | Ignore reason                                                 | What's missing                                                 |
| ------------------------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------- | -------------------------------------------------------------- |
| `test_mock_agent_real_mode_execution` | `tests/e2e-tests/acp-client-runs-scenario/tests/rest_harness_real_agent.rs` | "Requires AH_TEST_REAL_AGENT=1 env var and mock-agent binary" | Harness doesn't pass `--scenario` to mock-agent; gets 0 events |
| `test_real_agent_file_operations`     | same                                                                        | same                                                          | same                                                           |
| `test_real_agent_multi_turn`          | same                                                                        | same                                                          | same                                                           |
| `test_real_agent_timeout_handling`    | same                                                                        | same                                                          | same                                                           |

## Task endpoints are stubs — API redesign needed (7 tests)

| Test                                                    | File                                                                         | Ignore reason                                                                           |
| ------------------------------------------------------- | ---------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| `test_rest_harness_event_content`                       | `tests/e2e-tests/acp-client-runs-scenario/tests/rest_task_tool_execution.rs` | "Task endpoints are now stubs - RestTaskHarness needs redesign for session-centric API" |
| `test_rest_harness_file_read_execution`                 | same                                                                         | same                                                                                    |
| `test_rest_harness_file_write_execution`                | same                                                                         | same                                                                                    |
| `test_rest_harness_terminal_execution`                  | same                                                                         | same                                                                                    |
| `remote_task_manager_launches_task_against_mock_server` | `crates/ah-rest-server/tests/mock_server.rs`                                 | "Task endpoints are now stubs - needs redesign for session-centric API"                 |
| `remote_task_manager_replays_scenario_fast`             | same                                                                         | same                                                                                    |
| `rest_client_streams_scenario_events`                   | same                                                                         | same                                                                                    |

## Requires real LLM API Proxy and agents (7 tests)

| Test                                   | File                                                                        | Ignore reason                                                     |
| -------------------------------------- | --------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| `test_agent_harbor_strategy_execution` | `tests/e2e-tests/task-executor-integration/tests/native_vs_agent_harbor.rs` | "Requires LLM API Proxy and real agents"                          |
| `test_compare_simple_task_execution`   | same                                                                        | same                                                              |
| `test_native_bypasses_orchestration`   | same                                                                        | same                                                              |
| `test_one_off_strategy_selection`      | `tests/e2e-tests/task-executor-integration/tests/strategy_selection.rs`     | "Requires LLM API Proxy and real agents"                          |
| `test_planning_strategy_selection`     | same                                                                        | same                                                              |
| `test_research_strategy_selection`     | same                                                                        | same                                                              |
| `test_opencode_real_agent`             | `tests/e2e-tests/acp-client-runs-scenario/tests/rest_harness_real_agent.rs` | "Requires opencode-local acp and LLM access - run with --ignored" |

## Requires VM infrastructure (3 tests)

| Test                     | File                                              | Ignore reason                                                                      |
| ------------------------ | ------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `darwin_lifecycle`       | `crates/ah-harness-vm/tests/darwin_lifecycle.rs`  | "Requires pre-built macOS VM. Set DARWIN_VM_DIR env var and run with --ignored"    |
| `windows_lifecycle`      | `crates/ah-harness-vm/tests/windows_lifecycle.rs` | "Requires pre-built Windows VM. Set WINDOWS_VM_DIR env var and run with --ignored" |
| `test_ubuntu_enrollment` | `crates/ah-harness-vm/tests/ubuntu_enrollment.rs` | "This fails in the CI - most likely due to a timeout"                              |

## TUI/PTY input tests — crossterm hangs (4 tests)

| Test                                            | File                                                 | Ignore reason                                                           |
| ----------------------------------------------- | ---------------------------------------------------- | ----------------------------------------------------------------------- |
| `ds011_draft_card_text_entry`                   | `crates/ah-tui/tests/dashboard_integration_tests.rs` | "crossterm::event::read() hangs in PTY — input-dependent tests blocked" |
| `settings_dialog_via_options_click`             | same                                                 | same                                                                    |
| `shift_enter_multiline_pty`                     | same                                                 | same                                                                    |
| `enter_in_draft_focuses_textarea_then_launches` | `crates/ah-tui/tests/prd_input_tests.rs`             | "Pending implementation of Enter behavior parity with PRD"              |

## Benchmarks — intentionally excluded from regular suite (4 tests)

| Test                                   | File                                            | Ignore reason                                                    |
| -------------------------------------- | ----------------------------------------------- | ---------------------------------------------------------------- |
| `benchmark_workspace_terms_indexing`   | `crates/ah-core/tests/workspace_terms_bench.rs` | "benchmark test — runs against the full agent-harbor repository" |
| `benchmark_workspace_terms_lookup`     | same                                            | same                                                             |
| `benchmark_extended_streaming_session` | `crates/ah-cli/src/cloud_coding.rs`             | "Long-running benchmark"                                         |
| `benchmark_memory_pressure`            | same                                            | same                                                             |

## Architecture/design blockers (6 tests)

| Test                                      | File                                                 | Ignore reason                                                                     |
| ----------------------------------------- | ---------------------------------------------------- | --------------------------------------------------------------------------------- |
| `acp_terminal_only_scenario`              | `crates/ah-rest-server/tests/acp_prompt_scenario.rs` | "scenario playback closes socket early until timeline linger support is extended" |
| `test_api_cross_tenant_by_id_returns_404` | `crates/ah-rest-server/tests/tenant_isolation.rs`    | "Requires database-layer tenant enforcement (M5)"                                 |
| `test_api_list_only_shows_tenant_tasks`   | same                                                 | same                                                                              |
| `test_sandbox_blocks_ptrace_by_default`   | `crates/sandbox-core/tests/acceptance_e2e.rs`        | "Seccomp notify handler not installed in basic sandbox mode"                      |
| `test_sandbox_agentfs_daemon_reuse`       | `crates/ah-cli/tests/sandbox_workspace_agentfs.rs`   | "New sandbox design requires root privileges for chroot"                          |
| `test_external_pty_inject_channel`        | `crates/ah-recorder/src/passthrough_recorder.rs`     | "Requires integration-level timing coordination; see ah-cli tests"                |

## CI/flakiness issues (3 tests)

| Test                                           | File                                                  | Ignore reason                                                                                 |
| ---------------------------------------------- | ----------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `test_sandboxed_terminal_with_network_enabled` | `crates/ah-agents/tests/sandbox_integration_tests.rs` | "Flaky in CI - slirp4netns initialization timing varies under load with parallel test shards" |
| `test_kitty_comprehensive`                     | `crates/ah-mux/tests/integration_tests.rs`            | "TestSession kitty startup fails under nextest process isolation — use just test-mux-kitty"   |
| `test_measure_terminal_size`                   | `crates/ah-mux/tests/integration_tests.rs`            | "TODO: Add support for running this in GitHub Actions CI"                                     |

## Manual setup / hang risk (4 tests)

| Test                                            | File                        | Ignore reason                                     |
| ----------------------------------------------- | --------------------------- | ------------------------------------------------- |
| `integration_test_agent_record_branch_points`   | `crates/ah-cli/src/task.rs` | "requires manual setup and can hang indefinitely" |
| `integration_test_session_recording_codex`      | same                        | same                                              |
| `integration_test_session_recording_mock_agent` | same                        | same                                              |
| `integration_test_viewer_navigation`            | same                        | same                                              |

## No ignore reason string (4 tests)

| Test                                           | File                                                                       | Ignore reason                  |
| ---------------------------------------------- | -------------------------------------------------------------------------- | ------------------------------ |
| `test_native_tui_acp_parity`                   | `tests/e2e-tests/acp-client-runs-scenario/tests/matrix_harness_parity.rs`  | `#[ignore]` — no reason string |
| `test_opencode_harness_parity`                 | same                                                                       | `#[ignore]` — no reason string |
| `test_browser_executable_chromium_integration` | `tests/e2e-tests/ask-expert-integration/tests/browser_executable_tests.rs` | `#[ignore]` — no reason string |
| `test_browser_executable_full_workflow`        | same                                                                       | `#[ignore]` — no reason string |

## Mock server integration (2 tests)

| Test                           | File                                                | Ignore reason                                           |
| ------------------------------ | --------------------------------------------------- | ------------------------------------------------------- |
| `test_claude_with_mock_server` | `crates/ah-agents/tests/mock_server_integration.rs` | `#[ignore]` — requires feature flags (`claude`/`codex`) |
| `test_codex_with_mock_server`  | same                                                | `#[ignore]` — requires feature flags (`claude`/`codex`) |
