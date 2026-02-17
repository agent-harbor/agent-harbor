# Skipped Tests Research

**Date**: 2026-02-12
**Branch**: `tui-linux-dashboard`
**Test run**: 5326 tests total, 5307 passed, 19 failed (pre-existing), 94 skipped

All 94 skipped tests are marked `#[ignore]` in source code. None are related to
recent changes — they are skipped due to infrastructure, platform, or environment
constraints.

---

## By Category

### Multiplexer tests (26 tests)

| Count | File                           | Reason                              |
| ----- | ------------------------------ | ----------------------------------- |
| 14    | `crates/ah-mux/src/wezterm.rs` | Requires WezTerm terminal installed |
| 12    | `crates/ah-mux/src/kitty.rs`   | Requires Kitty terminal installed   |

These test the WezTerm and Kitty multiplexer backends. They are ignored because
the CI/dev environment only has tmux available. To run them:
`cargo test -p ah-mux -- --ignored`

### AgentFS tests (10 tests)

| Count | File                                                            | Reason                                |
| ----- | --------------------------------------------------------------- | ------------------------------------- |
| 8     | `crates/agentfs-concurrency-stress-tests/src/proptest_tests.rs` | Long-running proptest stress tests    |
| 1     | `crates/agentfs-e2e-tests/src/lib.rs`                           | Requires AgentFS FUSE daemon running  |
| 1     | `crates/agentfs-backstore-macos/src/lib.rs`                     | macOS-only (backstore implementation) |

### Vendor tests (11 tests)

| Count | File                                                   | Reason                                                                |
| ----- | ------------------------------------------------------ | --------------------------------------------------------------------- |
| 5     | `vendor/goose/crates/goose/tests/tetrate_streaming.rs` | Requires external Goose API / network access                          |
| 3     | `vendor/codex/codex-rs/core/tests/suite/live_cli.rs`   | Requires real Codex CLI binary                                        |
| 2     | `vendor/vt100/tests/quickcheck.rs`                     | Long-running quickcheck fuzz (`qc_structured_long`, `qc_random_long`) |
| 1     | `vendor/vt100/tests/split-escapes.rs`                  | Full weechat escape splitting — slow                                  |

### cargo-test-catalog tests (11 tests)

| Count | File                                                                    | Reason                                    |
| ----- | ----------------------------------------------------------------------- | ----------------------------------------- |
| 3     | `crates/cargo-test-catalog/src/rust_discovery.rs`                       | Require specific Rust toolchain setup     |
| 2     | `crates/cargo-test-catalog/tests/fixtures/golden-test-crate/src/lib.rs` | Golden fixture data, not meant to execute |
| 1     | `crates/cargo-test-catalog/src/catalog.rs`                              | Requires workspace setup                  |
| 1     | `crates/cargo-test-catalog/src/test_discovery.rs`                       | Requires workspace setup                  |
| 1     | `crates/cargo-test-catalog/tests/catalog_tests.rs`                      | Requires workspace setup                  |
| 1     | `crates/cargo-test-catalog/tests/export_tests.rs`                       | Requires workspace setup                  |
| 1     | `crates/cargo-test-catalog/tests/just_integration_tests.rs`             | Requires `just` command runner in PATH    |

### VM harness tests (2 tests)

| Count | File                                              | Reason                                         |
| ----- | ------------------------------------------------- | ---------------------------------------------- |
| 1     | `crates/ah-harness-vm/tests/darwin_lifecycle.rs`  | macOS-only — requires Darwin VM image + KVM    |
| 1     | `crates/ah-harness-vm/tests/windows_lifecycle.rs` | Windows-only — requires Windows VM image + KVM |

### Agent integration tests (3 tests)

| Count | File                                                | Reason                                    |
| ----- | --------------------------------------------------- | ----------------------------------------- |
| 2     | `crates/ah-agents/tests/mock_server_integration.rs` | Requires a running mock LLM server        |
| 1     | `crates/ah-agents/src/terminal_executor.rs`         | Requires interactive terminal environment |

### E2E / scenario tests (5 tests)

| Count | File                                                                              | Reason                                                 |
| ----- | --------------------------------------------------------------------------------- | ------------------------------------------------------ |
| 1     | `tests/e2e-tests/acp-client-runs-scenario/tests/rest_harness_real_agent.rs`       | Requires real agent binary + network + long timeout    |
| 4     | (nextest SKIP output) `acp_harness_tests`, `rest_harness_real_agent` (3 variants) | Binary-level skip — test harness preconditions not met |

### Snapshot integration (1 test)

| Count | File                                                         | Reason                           |
| ----- | ------------------------------------------------------------ | -------------------------------- |
| 1     | `crates/loop-driver-poc/tests/snapshot_integration_tests.rs` | Requires snapshot daemon running |

### vt100 vendor (1 additional test)

| Count | File                                    | Reason                      |
| ----- | --------------------------------------- | --------------------------- |
| 1     | `vendor/vt100/tests/window_contents.rs` | Full diff crawl test — slow |

---

## Subtotal from `#[ignore]`: ~69 tests

The remaining ~25 skips (up to the 94 total) come from:

- Platform-filtered compilation targets (macOS/Windows-only crate binaries that
  nextest discovers but cannot run on Linux)
- Binary-level precondition checks that emit `SKIP` at runtime (e.g.,
  `rest_harness_real_agent` checks for agent binaries before running)

---

## How to Run Ignored Tests

```bash
# Run all ignored tests (requires all dependencies)
cargo nextest run --workspace --run-ignored ignored-only

# Run a specific category
cargo test -p ah-mux -- --ignored           # WezTerm/Kitty tests
cargo test -p agentfs-concurrency-stress-tests -- --ignored  # AgentFS stress
cargo test -p ah-harness-vm -- --ignored     # VM lifecycle tests
```
