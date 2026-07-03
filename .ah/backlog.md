# Mission

STATUS: Drive the current `just test-rust` baseline to green without weakening tests.
STATUS: Add regression coverage for every confirmed product or harness issue.
STATUS: Preserve unrelated user or generated working-tree changes.

# Iterations

1. completed - Packaging stance coverage:
   - Root cause: the hot-upgrade packaging inventory found legitimate runtime-sensitive components that had no documented stance mapping: `ah-platform-access-point`, Electron `cli/lib`, and the `onnxruntime-portable` dylib closure.
   - Changed files: `crates/ah-cli/tests/milestone_lint_hot_upgrade_packaging_docs.rs`, `specs/Public/Packaging.md`.
   - Regression coverage: the existing executable packaging-doc test now maps `ah-platform-access-point` and `onnxruntime-portable` to documented stance rows, including the Electron `cli/lib` packaging source.
   - Tests run: `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli --test milestone_lint_hot_upgrade_packaging_docs verify_hot_upgrade_component_stance_is_complete` passed: 1 test run, 1 passed, 4 skipped.
   - Remaining failures: archived baseline drops from 25 to 24 expected failures once the current changes are included; terminal and procfs passes remain active/pending below.
2. completed - Procfs sleeping-state test:
   - Root cause: `test_linux_syscall_sleeping` used a fixed 100 ms delay before asserting that `/bin/sleep`'s main thread was in `ProcessState::Sleeping`, making the test timing-sensitive under instrumentation and load.
   - Changed files: `crates/ah-proc-inspect/src/linux/tests.rs`.
   - Regression coverage: the test now polls up to 3 seconds for the child process main thread to reach the expected sleeping state and reports observed thread states on timeout.
   - Tests run: `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-proc-inspect test_linux_syscall_sleeping` passed: 1 test run, 1 passed, 73 skipped.
   - Remaining failures: archived baseline drops from 24 to 23 expected failures once the current changes are included; terminal remains active and the next pass should target a high-leverage unresolved cluster.
1.1 completed - JUnit failure triage:
   - Commit SHA(s): `55952ad`.
   - Closed: open item 1. `target/nextest/default/junit.xml` and `.ah/failed-tests-2026-07-02.txt` were reconciled into concrete clusters; the generic triage item was removed from `# Open Items`.
   - Before/after counts: archived baseline remains 17847 total, 17822 passed, 25 JUnit failed/error entries, 0 errors, 0 skipped. No fresh full baseline was run. Existing completed passes account for 2 entries (`ah-cli::milestone_lint_hot_upgrade_packaging_docs`, `ah-proc-inspect::linux::tests::test_linux_syscall_sleeping`), so expected unresolved remains 23 before a fresh `just test-rust`.
   - Cluster map for the 23 unresolved entries:
     - 11 AHR/snapshot/request-capture entries: `ah-tui::snapshot_indicator_integration::*` (10) plus `ah-command-trace-e2e-tests::transparent_capture_ahr::transparent_request_capture_ahr_matrix_records_llm_requests`; evidence paths: `.ah/test-results-failures-2026-07-02.txt`, `crates/ah-tui/src/record.rs`, `crates/ah-tui/tests/snapshot_indicator_integration.rs`, `crates/ah-command-trace-e2e-tests/tests/transparent_capture_ahr.rs`.
     - 2 task/session state entries: `ah-cli::daemon_rest::session_list_restarts_unhealthy_local_daemon_before_listing` and `ah-rest-server::session_liveness_state::test_session_state_persisted_and_exposed`; evidence paths: `.ah/test-results-failures-2026-07-02.txt`, `crates/ah-cli/tests/daemon_rest.rs`, `crates/ah-rest-server/tests/session_liveness_state.rs`.
     - 2 OpenCode ACP entries: `acp-client-runs-scenario::live_advanced::e2e_live_mode_change` and `ah-cli::acp_models_merge::access_point_merges_models_with_prefixes`; evidence paths: `.ah/test-results-failures-2026-07-02.txt`, `tests/e2e-tests/acp-client-runs-scenario/tests/live_advanced.rs`, `crates/ah-cli/tests/acp_models_merge.rs`, `tests/e2e-tests/acp-client-runs-scenario/src/config_gen.rs`.
     - 1 terminal recorder entry: `ah-agents::acp_session::tests::terminal_create_output_wait_release_round_trips_without_hanging`; evidence paths: `.ah/test-results-failures-2026-07-02.txt`, `crates/ah-agents/src/acp_session.rs`, `crates/ah-recorder/src/pty.rs`.
     - 2 nextest timeout/harness entries: `ah-cli::repo_init_integration::repo_init_runs_agent_session_with_mock_provider` and `llm-api-proxy::agent_request_fixtures::e2e_capture_command_updates_canonical_fixtures`; evidence paths: `target/nextest/default/junit.xml`, `.config/nextest.toml`, `crates/ah-cli/tests/repo_init_integration.rs`, `crates/llm-api-proxy/tests/agent_request_fixtures.rs`.
     - 4 service/environment singletons: `ah-cli::enrollment_daemon_reconnect::revoked_svid_causes_graceful_shutdown`, `ah-rest-server::chat_matrix_addressed_only::chat_matrix_addressed_only_email`, `ah-rest-server::irc_m2::irc_channel_flow_b_workspace_picker`, `ah-harness-vm::ubuntu_lifecycle::ubuntu_lifecycle`; evidence path: `.ah/test-results-failures-2026-07-02.txt`.
     - 1 IDE stream singleton: `ide-e2e-harness::scenarios_saturation_matrix::scenario_all_editors_saturation_matrix`; evidence path: `.ah/test-results-failures-2026-07-02.txt`.
   - New issues uncovered: the two timeout entries had no useful panic output in `.ah/test-results-failures-2026-07-02.txt`; direct JUnit inspection classified them as `test timeout`. `repo_init_runs_agent_session_with_mock_provider` contains a 90s internal wait per matrix cell but has no matching nextest override, while `e2e_capture_command_updates_canonical_fixtures` invokes `cargo build` inside the test via `build_capture_binary()`.
1.2 completed - Shared AHR snapshot/request-capture event fusion:
   - Commit SHA(s): `a33bd1dac`.
   - Closed: open item 1. The 10 `ah-tui::snapshot_indicator_integration::*` entries and `ah-command-trace-e2e-tests::transparent_capture_ahr::transparent_request_capture_ahr_matrix_records_llm_requests` are covered by `crates/ah-tui/src/record.rs`, `crates/ah-tui/tests/snapshot_indicator_integration.rs`, `crates/ah-core/src/expected_events_client.rs`, and `crates/ah-command-trace-e2e-tests/tests/transparent_capture_ahr.rs`.
   - Before/after counts: expected unresolved dropped from 23 to 12 before a fresh `just test-rust`. No fresh full baseline was run.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-command-trace-e2e-tests transparent_request_capture_ahr_matrix_records_llm_requests` passed: 1 run, 1 passed, 61 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui snapshot_indicator_cursor` passed: 4 run, 4 passed, 1848 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui snapshot_indicator_codex` passed: 4 run, 4 passed, 1848 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui snapshot_indicator_gemini` passed: 4 run, 4 passed, 1848 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui snapshot_indicator_claude_code` passed: 1 run, 1 passed, 1851 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui snapshot_indicator_gutter_line_correspondence` first reproduced the stale status-bar assertion, then passed after the test update: 1 run, 1 passed, 1851 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui request_capture_record_tests` passed: 14 run, 14 passed, 1838 skipped.
   - New issues uncovered: none added. `snapshot_indicator_gutter_line_correspondence` was a stale assertion against retired `Last snapshot at line N` / `Scroll:` status-bar copy; `a33bd1dac` keeps the assertion meaningful by validating compact `current/total ↕` gutter correspondence against replayed AHR snapshot lines.
1.3 completed - Repo-init nextest timeout coverage:
   - Commit SHA(s): `c026c2bd5`.
   - Closed: former open item 1 timeout-before-diagnostics layer. `c026c2bd5` covers `.config/nextest.toml` and `crates/cargo-test-catalog/tests/nextest_resource_config_tests.rs`.
   - Before/after counts: expected unresolved remains 12 before a fresh `just test-rust`; the same test is still unresolved, but the nextest-timeout failure mode now has default-profile coverage and the focused target reaches its own log-path diagnostics.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli repo_init_runs_agent_session_with_mock_provider` failed: 1 run, 0 passed, 1 failed, 2203 skipped. Evidence: `target/nextest/single/junit.xml`, `target/test-logs/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client-127386-1783038152766944052/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client.command.log`.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package cargo-test-catalog repo_init_mock_provider_matrix_has_default_timeout_budget` passed: 1 run, 1 passed, 764 skipped.
   - New issues uncovered: Section 5 item 1 now tracks the focused repo-init launch failure exposed after timeout coverage.
1.4 completed - Repo-init child launch diagnostics:
   - Commit SHA(s): `5a0dcb9ce`.
   - Closed: the child-exit/status/env evidence layer of open item 1. `5a0dcb9ce` covers `crates/tui-testing/src/runner.rs`, `crates/tui-testing/src/runner_stub.rs`, and `crates/ah-cli/tests/repo_init_integration.rs`.
   - Before/after counts: expected unresolved remains 12 before a fresh `just test-rust`. Section 5 open items increased from 7 to 8 because the focused failure was narrowed by one layer but not closed.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli repo_init_runs_agent_session_with_mock_provider` failed: 1 run, 0 passed, 1 failed, 2203 skipped. Evidence: `target/test-logs/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client-2994055-1783040598281466118/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client.command.log`.
   - New issues uncovered: Section 5 item 8 tracks the next-layer product fix shape around silent mock fallback after a real local/session launch failure.
1.5 completed - Repo-init real launch path:
   - Commit SHA(s): `67b01b45f`.
   - Closed: open items 1 and 8. `67b01b45f` covers `crates/ah-cli/src/task.rs` and `crates/ah-cli/tests/repo_init_integration.rs`.
   - Before/after counts: expected unresolved dropped from 12 to 11 before a fresh `just test-rust`; Section 5 open items dropped from 8 to 6.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli repo_init_runs_agent_session_with_mock_provider` reproduced the original failure: 1 run, 0 passed, 1 failed, 2203 skipped. Evidence: `target/test-logs/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client-3610069-1783041312659140125/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client.command.log`.
     - Same command after the product fallback change exposed the env-launcher assertion layer: 1 run, 0 passed, 1 failed, 2203 skipped. Evidence: `target/test-logs/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client-124685-1783041921349943436/repo_init_runs_agent_session_with_mock_provider_codex_ah_ui_uses_acp_client.command.log`.
     - Same command after the repo-init fake-tmux harness update passed: 1 run, 1 passed, 2203 skipped.
   - Additional verification: `git commit` pre-commit hooks passed for `67b01b45f`, including workspace `clippy`, `prettier`, `cargo fmt`, and SPDX checks.
   - New issues uncovered: none added. Ambient Kitty without remote control and tmux env-launcher command wrapping were both handled in `67b01b45f`.
1.6 completed - LLM request fixture capture binary reuse:
   - Commit SHA(s): `22e1c7d2b`.
   - Closed: open item 1. `22e1c7d2b` covers `crates/llm-api-proxy/tests/agent_request_fixtures.rs`.
   - Before/after counts: expected unresolved dropped from 11 to 10 before a fresh `just test-rust`; Section 5 open items dropped from 6 to 5.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package llm-api-proxy e2e_capture_command_updates_canonical_fixtures` before the fix passed but the test body ran for 121.294s and printed the nextest 60s slow warning: 1 run, 1 passed, 527 skipped.
     - Same command after `22e1c7d2b` passed with the test body finishing in 0.030s: 1 run, 1 passed, 527 skipped.
   - Additional verification: `git commit` pre-commit hooks passed for `22e1c7d2b`, including workspace `clippy`, `prettier`, `cargo fmt`, and SPDX checks.
   - New issues uncovered: none added.
1.7 completed - Session state visibility and stale daemon restart harness:
   - Commit SHA(s): `6cf67eda9`.
   - Closed: open item 1. `6cf67eda9` covers `crates/ah-rest-server/tests/session_liveness_state.rs` and `crates/ah-cli/tests/daemon_rest.rs`.
   - Before/after counts: expected unresolved dropped from 10 to 8 before a fresh `just test-rust`; Section 5 open items dropped from 5 to 4.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-rest-server test_session_state_persisted_and_exposed` reproduced the stale M0 assertion: 1 run, 0 passed, 1 failed, 1145 skipped.
     - Same command after `6cf67eda9` passed: 1 run, 1 passed, 1145 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli session_list_restarts_unhealthy_local_daemon_before_listing` first failed before the stale-daemon probe because the fake control socket exceeded Unix `sun_path`; after `6cf67eda9` passed: 1 run, 1 passed, 2203 skipped.
     - `just fmt-rust-check` passed.
   - Additional verification: `git commit` pre-commit hooks passed for `6cf67eda9`, including workspace `clippy`, `prettier`, `cargo fmt`, and SPDX checks.
   - New issues uncovered: none added. The CLI rerun exposed a test-harness path-length layer, fixed in the same commit so the test reaches the stale-daemon restart behavior.
1.8 completed - OpenCode ACP mode and model handling:
   - Commit SHA(s): `09cad168c`.
   - Closed: open item 1. `09cad168c` covers `tests/e2e-tests/acp-client-runs-scenario/src/config_gen.rs`, `crates/ah-core/src/acp_probing.rs`, and `crates/ah-cli/tests/acp_models_merge.rs`.
   - Before/after counts: expected unresolved dropped from 8 to 6 before a fresh `just test-rust`; Section 5 open items dropped from 4 to 3.
   - Tests run:
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package acp-client-runs-scenario e2e_live_mode_change` passed: 1 run, 1 passed, 966 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli access_point_merges_models_with_prefixes` reproduced the original readiness failure: 1 run, 0 passed, 1 failed, 2203 skipped.
     - Same command after the readiness update exposed an OpenCode `configOptions` model-list timeout: 1 run, 0 passed, 1 timed out, 2204 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli opencode_readiness_accepts_current_and_legacy_log_lines` passed: 1 run, 1 passed, 2204 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-core extracts_models_from` passed: 2 run, 2 passed, 614 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-cli access_point_merges_models_with_prefixes` after `09cad168c` passed: 1 run, 1 passed, 2204 skipped.
     - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just fmt-rust-check` passed.
   - Additional verification: `git commit` pre-commit hooks passed for `09cad168c`, including workspace `clippy`, `prettier`, `cargo fmt`, and SPDX checks.
   - New issues uncovered: none added. The intermediate `configOptions` timeout was the next layer of the same OpenCode ACP model-handling item and is fixed in `09cad168c`.

# Active Passes

- in progress - Terminal exit-code round-trip:
  - Target failure: `ah-agents::acp_session::tests::terminal_create_output_wait_release_round_trips_without_hanging`.
  - Root cause under test: local PTY capture observed process exit via `try_wait()` but then called `wait()` later, which can lose the already-observed `portable-pty` exit status on some backends. The local rerun also exposed command-trace preload chatter in the deterministic `cat` echo-agent harness, so the harness now removes the preload from the echo child and scans for JSON-RPC replies instead of trusting the first stdout line. A post-harness rerun then exposed a second recorder-layer leak: `PtyRecorder::spawn` inherited Agent Harbor's ambient `LD_PRELOAD`/`AH_CMDTRACE_*` from the outer dogfooding command, bypassing the recorder's explicit `trace_shim_path` configuration and causing `terminal/create` to fail before the PTY socket became ready.
  - Changed files: `crates/ah-recorder/src/pty.rs`, `crates/ah-agents/src/acp_session.rs`.
  - Verification commands:
    - `just test-rust-single terminal_create_output_wait_release_round_trips_without_hanging` was interrupted after spending over 2 hours in workspace `cargo test --no-run` compilation before producing the focused test result.
    - `just test-rust-package ah-agents terminal_create_output_wait_release_round_trips_without_hanging` completed after the broad helper build and failed before the original exit-code assertion: `terminal/create reply must include result.terminalId string`.
    - `just test-results-output terminal_create_output_wait_release_round_trips_without_hanging` confirmed the local failure and showed active command-trace preload output around the test.
    - `just test-rust-package ah-agents terminal_create_output_wait_release_round_trips_without_hanging` after harness hardening reached the test body but failed with `terminal/create failed: Terminal executor error: Terminal recorder failed to start`; stderr showed inherited command-trace preload hooks in the PTY startup path.
    - `just test-rust-package ah-recorder command_trace_env` passed 2 focused recorder env-inheritance regression tests.
    - `just test-rust-package ah-agents terminal_create_output_wait_release_round_trips_without_hanging` after recorder env filtering still failed at `terminal/create failed: Terminal executor error: Terminal recorder failed to start` under the ambient dogfooding trace environment.
    - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-agents terminal_create_output_wait_release_round_trips_without_hanging` still failed at the same `terminal/create` recorder-start error; the wrapper process still emitted command-trace preload output before `env -u` could isolate the test.
    - `just test-results-output terminal_create_output_wait_release_round_trips_without_hanging` confirmed there is no deeper error chain in the captured JUnit output beyond `Terminal recorder failed to start`.
  - Regression coverage added: `crates/ah-recorder/src/pty.rs` now covers that ambient command-trace loader vars are not inherited unless the recorder config explicitly requests them, while explicit recorder injection remains preserved.
  - Current evidence: the recorder env-filter unit coverage passes, but the ACP terminal integration still fails before the original exit-code assertion when run from this preloaded dogfooding shell. The next terminal step needs direct recorder/executor diagnostics rather than another wrapper-level rerun.
# Test Status

- Baseline command: `just test-rust`
- Baseline timestamp: 2026-07-02T16:20:00+03:00 through 2026-07-02T16:38:00+03:00
- Baseline result: 17845 nextest tests run; 17820 passed; 23 failed; 2 timed out; 78 nextest-skipped; 183 total skipped according to `.ci-skipped-tests/report.txt`.
- Parsed JUnit summary: 17847 total; 17822 passed; 25 failed; 0 errors; 0 skipped; 13709.12s.
- Current failed tests: 25 as of 2026-07-02T16:40:48+03:00.
- Expected unresolved tests after completed passes: 6, before a fresh baseline rerun.
- Failure summary: `.ah/failed-tests-2026-07-02.txt`.
- Failure logs: `.ah/test-results-failures-2026-07-02.txt`.
- Rerun filter: `.ah/rerun-filter-2026-07-02.txt`.

# Working Tree Notes

- Existing in-progress fixes before campaign launch:
  - `crates/ah-rest-server/tests/session_snapshot_reclaim.rs`
  - `crates/ah-tui/src/record.rs`
  - `crates/ah-tui/tests/snapshot_indicator_integration.rs`
  - `tests/unified-e2e/complete-rest-coverage.yaml`
  - `tests/e2e-tests/agent-activity-integration/src/snapshots/*__160x50.snap`
- Pre-existing or unrelated generated/spec changes to preserve:
  - `agent-requests/claude/unknown/tools.json`
  - `agent-requests/claude/test/`
  - `specs/Public/Agent-Browsers/Agent-Browser-Profiles.md`
  - `specs/Public/Browser-Automation/README.md`

# Open Items

1. medium - Fix terminal wait/release exit code handling in `ah-agents` and ambient recorder command-trace leakage in `ah-recorder`.
2. medium - Reproduce and split service/environment singletons only after proving product vs harness vs host prerequisite: enrollment revocation status, addressed-only email delivery, IRC NAMES membership, and QEMU daemonization.
3. medium - Fix IDE saturation matrix selected-stream failure.

# Campaign Conventions

- Start each pass from the failure artifacts listed in `# Test Status`.
- Use the narrowest documented `just test-*` target that reproduces the selected issue.
- Do not disable, skip, ignore, delete, or weaken tests or assertions.
- For each confirmed bug, add automated regression coverage at the lowest meaningful layer and any needed higher-layer coverage.
- Append an iteration entry after every completed pass with root cause, changed files, commands run, and remaining failures.
