# Launcher Commands Integration Tests

## Purpose

This crate tests the direct agent launcher CLI commands (`ah codex`, `ah claude`,
`ah copilot`, etc.) that replace the verbose `ah agent start --agent <type>` syntax.

The tests verify three concerns:

1. **Flag wiring** — that `CommonAgentFlags` correctly maps CLI flags to
   `AgentStartArgs` fields (sandbox defaults, MCP convenience flags, ACP mode,
   desktop/browser shortcuts, workspace flags).
2. **CLI surface** — that all 9 launcher subcommands exist and expose the expected
   flags in `--help` output.
3. **E2E execution** — that `ah codex` can execute a scenario against the
   `LlmMockServer` and produce expected file-system side effects.

## Test Structure

```
tests/e2e-tests/launcher-commands/
├── AGENTS.md                          # This file
├── Cargo.toml                         # Test crate with dev-dependencies
├── src/
│   ├── lib.rs                         # Shared utilities: ProxyHandle, binary resolution
│   └── private_daemon.rs              # A test's own local daemon: isolation env, stop guard, leak check
└── tests/
    ├── launcher_basic.rs              # E2E: ah codex executes scenario, writes files
    ├── launcher_sandbox.rs            # CLI: sandbox and MCP flags in --help
    ├── launcher_recording.rs          # CLI: recording interface flags, all launchers exist
    ├── launcher_desktop_browser.rs    # CLI: --desktop, --browser, --web in --help
    ├── launcher_acp.rs               # CLI: --acp flag in all launchers
    ├── launcher_resume_carry.rs      # E2E: resumed launch carries the seeded session (real agents)
    └── launcher_task_window.rs       # E2E: `ah task` window holds only the session pane (private tmux)
```

Unit tests for flag wiring live in `crates/ah-cli/src/common_agent_flags.rs` (30 tests).

## Prerequisites

- `ah` binary built (`cargo build -p ah-cli`)
- `llm-api-proxy` binary built (`cargo build -p llm-api-proxy`)
- Both are built automatically by `just test-rust` via `CARGO_BUILD_RUST_TEST_BINARIES`

If a required binary is missing, tests fail with a clear error suggesting
`just test-rust` or `cargo build -p <package>`.

## Running Tests

```bash
# Run all launcher tests
just test-rust-single launcher_commands

# Run a specific test file
just test-rust-single launcher_basic

# Run the unit tests (in ah-cli)
just test-rust-single common_agent_flags
```

## Scenario Files

Test scenarios live in `tests/scenarios/launcher/`:

- `basic_launcher.yaml` — simple scenario that writes `greeting.txt`

Scenarios use the standard Scenario Format and are served by
`llm-api-proxy test-server`. They must use `assistant` blocks (not bare
`think` blocks) to be compatible with the test-server's LLM API translation.

## Architecture

The E2E test (`launcher_basic.rs`) spawns real processes:

```
Test Runner
  ├─ spawns: llm-api-proxy test-server --scenario-file basic_launcher.yaml
  └─ spawns: ah codex --non-interactive --no-sandbox --llm-api <url> "prompt"
                └─ AgentStartArgs::run()
                    └─ codex agent → LLM API Proxy → scenario responses
```

A launch that registers a session starts the local daemon (`ah daemon serve`,
no idle timeout), which outlives the launch. Every test that runs such a launch
gives it the isolation of `private_daemon::private_daemon_env` and holds a
`PrivateDaemonStop` (or a fixture whose `Drop` calls
`private_daemon::stop_private_daemon`), so the daemon is stopped by the pid in
the test's own pid file whether the test passes or fails. `ah` has no
`daemon stop` command; never stop a daemon by name or pattern.

The CLI flag tests (`launcher_sandbox.rs`, etc.) run `ah <agent> --help` and
verify flag presence. These are fast (< 1s each) and don't need the proxy.
