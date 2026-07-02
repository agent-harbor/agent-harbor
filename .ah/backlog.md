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
   - Commit SHA(s): TBD after commit.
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
- in progress - Transparent request-capture AHR event fusion:
  - Target failure: `ah-command-trace-e2e-tests::transparent_capture_ahr::transparent_request_capture_ahr_matrix_records_llm_requests`.
  - Reproduced with: `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-command-trace-e2e-tests transparent_request_capture_ahr_matrix_records_llm_requests`.
  - Current result: still fails with `claude should record exactly one LLM request; non-LLM pass-through must not emit one`, `left: 0`, `right: 1`.
  - Current evidence: the backend request is routed through the MITM path, and monitoring capabilities advertise request capture, but no `LlmRequest` session event is present in the AHR.
  - Root cause under test: post-exit AHR event drain only waited for the notification listener when the `AH_REQUEST_CAPTURE` transparent flag was active. The standalone `ah agent record` MITM path has a notification socket and `LlmRequest` events but no transparent env flag, so a fast headless child can exit before the listener forwards the final event into the recorder channel.
  - Changed files: `crates/ah-tui/src/record.rs`.
  - Regression coverage: `post_exit_drain_persists_llm_events_from_notification_listener` now documents that queued `LlmRequest` events from the listener are persisted without relying on the transparent-capture flag.
  - Verification commands:
    - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-tui post_exit_drain_persists_llm_events_from_notification_listener` passed: 1 test run, 1 passed, 1851 skipped.
    - `env -u LD_PRELOAD -u DYLD_INSERT_LIBRARIES -u AH_CMDTRACE_SOCKET -u AH_CMDTRACE_LOG just test-rust-package ah-command-trace-e2e-tests transparent_request_capture_ahr_matrix_records_llm_requests` still failed with the original `left: 0`, `right: 1` assertion.
    - `just test-results-output transparent_request_capture_ahr_matrix_records_llm_requests` confirmed there is no additional panic context beyond the missing `LlmRequest`.
  - Revised evidence: the listener drain fix is covered and necessary for notification-socket events, but the e2e still records zero events. The next step is to inspect whether the raw TLS MITM proxy emits the `LlmRequest` notification in this standalone path, or whether the recorder listens to a different socket/path than the proxy uses.
# Test Status

- Baseline command: `just test-rust`
- Baseline timestamp: 2026-07-02T16:20:00+03:00 through 2026-07-02T16:38:00+03:00
- Baseline result: 17845 nextest tests run; 17820 passed; 23 failed; 2 timed out; 78 nextest-skipped; 183 total skipped according to `.ci-skipped-tests/report.txt`.
- Parsed JUnit summary: 17847 total; 17822 passed; 25 failed; 0 errors; 0 skipped; 13709.12s.
- Current failed tests: 25 as of 2026-07-02T16:40:48+03:00.
- Expected unresolved tests after completed passes: 23, before a fresh baseline rerun.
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

1. high - Fix shared AHR snapshot/request-capture event fusion across the 10 `ah-tui::snapshot_indicator_integration::*` failures and `ah-command-trace-e2e-tests::transparent_capture_ahr::transparent_request_capture_ahr_matrix_records_llm_requests`.
2. high - Fix `ah-cli::repo_init_integration::repo_init_runs_agent_session_with_mock_provider` timing out before its own log-path diagnostics; align nextest timeout coverage with the 90s-per-cell harness in `crates/ah-cli/tests/repo_init_integration.rs` or prove a product hang with the focused `just test-rust-package ah-cli repo_init_runs_agent_session_with_mock_provider` target.
3. high - Fix `llm-api-proxy::agent_request_fixtures::e2e_capture_command_updates_canonical_fixtures` timing out while `build_capture_binary()` performs an in-test `cargo build`; prefer reusing the nextest-built binary or add a targeted timeout override only after a focused rerun proves the command itself is healthy.
4. high - Fix task/session state visibility and daemon restart failures in `ah-rest-server` and `ah-cli`: `session_list_restarts_unhealthy_local_daemon_before_listing` (`no such table: sessions` after stale daemon restart) and `test_session_state_persisted_and_exposed` (`running` vs `resuming`).
5. high - Fix live ACP/OpenCode mode/model handling failures in `acp-client-runs-scenario::live_advanced::e2e_live_mode_change` (`mode not found: code`) and `ah-cli::acp_models_merge::access_point_merges_models_with_prefixes` (`opencode-local acp exited before signaling readiness`).
6. medium - Fix terminal wait/release exit code handling in `ah-agents` and ambient recorder command-trace leakage in `ah-recorder`.
7. medium - Reproduce and split service/environment singletons only after proving product vs harness vs host prerequisite: enrollment revocation status, addressed-only email delivery, IRC NAMES membership, and QEMU daemonization.
8. medium - Fix IDE saturation matrix selected-stream failure.

# Campaign Conventions

- Start each pass from the failure artifacts listed in `# Test Status`.
- Use the narrowest documented `just test-*` target that reproduces the selected issue.
- Do not disable, skip, ignore, delete, or weaken tests or assertions.
- For each confirmed bug, add automated regression coverage at the lowest meaningful layer and any needed higher-layer coverage.
- Append an iteration entry after every completed pass with root cause, changed files, commands run, and remaining failures.
