# ACP Client Runs Scenario - E2E Test Suite

End-to-end testing framework for the Agent Client Protocol (ACP). This crate validates
ACP protocol compliance across multiple AI coding agents using scenario-driven tests.

## Overview

The test suite supports:

- **Multiple agents**: OpenCode, Codex, Claude Code, Goose, MockAgent
- **Multiple delivery mechanisms**: Direct ACP, LocalTaskManager, REST API + SSE
- **Matrix testing**: Run the same scenario across all agents and harnesses
- **Event parity validation**: Verify consistent behavior across delivery mechanisms

### Test Architecture Philosophy

These tests mock **only the LLM Provider** via the LLM API Proxy. Everything else runs
for real:

1. **Real agents** (OpenCode, Codex, Claude Code, Goose) process prompts normally
2. **Real tool execution**: When agents invoke tools (file reads, terminal commands),
   the test's ACP client (`TestAcpClient`) actually executes them on a test filesystem
3. **Real side-effects**: Tool executions create real files, run real commands
4. **Assertions verify outcomes**: Tests check actual filesystem state, not mocked results

This architecture ensures we test the complete agent → ACP → tool execution → result
pipeline, with only the LLM responses being scripted via scenario files.

For technical architecture details, see [E2E-Test-Design.md](E2E-Test-Design.md).

## Current Implementation Status

| Component         | Status   | Notes                                                                       |
| ----------------- | -------- | --------------------------------------------------------------------------- |
| TestHarness trait | Complete | Full abstraction in `test_harness.rs`                                       |
| AcpClientHarness  | Partial  | Works for real agents; builder has LocalSet issues; cannot use MockAgent    |
| LocalTaskHarness  | Complete | Works with mock-agent; `inject_tool_result()` not yet implemented           |
| RestTaskHarness   | Complete | Uses ScenarioPlayback; same limitations as LocalTaskHarness                 |
| Harness Matrix    | Complete | Parity tests pass for LocalTask + RestTask; AcpClient skipped for MockAgent |

### Known Limitations

1. **AcpClientHarness + MockAgent**: AcpClientHarness cannot be used with MockAgent because
   MockAgent reads scenarios directly and doesn't connect to the LLM API Proxy. For
   deterministic testing, use LocalTaskHarness with MockAgent instead.

2. **RestTaskHarness uses Simulation Mode**: The current RestTaskHarness implementation
   uses `ScenarioPlaybackOptions` which **does NOT spawn mock-agent or execute any tools**.
   It replays pre-scripted events directly from the scenario file. This tests the HTTP/SSE
   network path but NOT the end-to-end ACP pipeline or tool execution.
   See [DESIGN.md](DESIGN.md#3-resttaskharness-rest-api--sse) for details.

3. **Multi-turn Conversations**: Limited support - prompt injection beyond initial launch
   requires further implementation work.

Note: The `inject_tool_result()` method in TestHarness is a placeholder for an optional
"simulation mode" where tool results could be scripted instead of executed. This is NOT
needed for normal integration tests - `TestAcpClient` handles tool execution automatically
by responding to agent ACP requests (read_text_file, create_terminal, etc.).

## Quick Start

### Run All Tests

```bash
# Run the complete test suite
just test-rust -p acp-client-runs-scenario

# Run with verbose output
just test-rust-verbose -p acp-client-runs-scenario
```

### Run Specific Test Categories

```bash
# Matrix tests (run scenarios across multiple agents)
just test-rust-single matrix_simple_text
just test-rust-single matrix_tool_call

# Harness parity tests (verify event consistency)
just test-rust-single matrix_harness_parity_simple_text

# Live E2E tests (real agent + proxy integration)
just test-rust-single e2e_live_simple_text_opencode

# LocalTaskHarness tests
just test-rust-single test_file_reads_via_local_harness

# ACP harness tests
just test-rust-single test_acp_harness_simple_prompt
```

### Run Tests for a Specific Agent

```bash
# Filter by agent name in test name
cargo nextest run -p acp-client-runs-scenario -E 'test(/opencode/)'
cargo nextest run -p acp-client-runs-scenario -E 'test(/codex/)'
cargo nextest run -p acp-client-runs-scenario -E 'test(/claude_code/)'
```

## Test Categories

### Matrix Tests (`matrix_*.rs`)

Run the same scenario across multiple agents, handling agent-specific quirks:

| Test File              | Coverage                         |
| ---------------------- | -------------------------------- |
| `matrix_simple.rs`     | Basic prompt/response            |
| `matrix_tools.rs`      | Tool invocation                  |
| `matrix_multi_turn.rs` | Multi-turn conversations         |
| `matrix_thinking.rs`   | Thinking blocks (Anthropic)      |
| `matrix_advanced.rs`   | Cancellation, modes, permissions |

### Harness Parity Tests (`matrix_harness_parity.rs`)

Verify that the same scenario produces equivalent events across all three
delivery mechanisms (AcpClient, LocalTask, RestTask).

### Live E2E Tests (`live_*.rs`)

Full end-to-end tests with real agents and the LLM API Proxy:

| Test File            | Coverage                |
| -------------------- | ----------------------- |
| `live_simple.rs`     | Basic integration       |
| `live_tools.rs`      | Tool execution          |
| `live_multi_turn.rs` | Conversation continuity |
| `live_advanced.rs`   | Cancellation, modes     |
| `live_api_styles.rs` | OpenAI vs Anthropic API |

### Harness-Specific Tests

| Test File                     | Harness           |
| ----------------------------- | ----------------- |
| `acp_harness_tests.rs`        | Direct ACP client |
| `local_task_harness_tests.rs` | LocalTaskManager  |
| `rest_task_harness_tests.rs`  | REST API + SSE    |

## Agent Availability

Tests gracefully skip when agent binaries are not available. To check which
agents are available in your environment:

```bash
# Check individual agents
which opencode-local
which codex-acp
which claude-code-acp
which goose-local
which mock-agent
```

The `mock-agent` binary is always available in the nix dev shell and provides
a spec-compliant reference implementation for testing.

## Environment Variables

| Variable            | Purpose                                      |
| ------------------- | -------------------------------------------- |
| `RUST_LOG`          | Set logging level (debug, info, warn, error) |
| `OPENAI_API_KEY`    | Required for Codex authentication tests      |
| `ANTHROPIC_API_KEY` | Required for Claude Code tests               |

## Writing New Tests

### Basic Matrix Test

```rust
use acp_client_runs_scenario::{
    matrix_runner::run_matrix_test,
    agent_types::AgentType,
    test_template::run_agent_scenario_test,
};

#[tokio::test(flavor = "multi_thread")]
async fn matrix_my_feature() -> anyhow::Result<()> {
    let agents = vec![
        AgentType::OpenCode,
        AgentType::Codex,
        AgentType::ClaudeCode,
        AgentType::MockAgent,
    ];

    let scenario_path = scenarios_dir().join("e2e/my_scenario.yaml");

    let results = run_matrix_test(&agents, &scenario_path, |agent, path| async move {
        run_agent_scenario_test(agent, path).await
    }).await;

    // At least one agent should pass, or all should be skipped
    assert!(results.has_passes() || results.all_skipped());
    Ok(())
}
```

### Harness Parity Test

```rust
use acp_client_runs_scenario::{
    harness_matrix::{run_harness_matrix_test, HarnessType},
    agent_types::AgentType,
};

#[tokio::test(flavor = "multi_thread")]
async fn harness_parity_my_scenario() -> anyhow::Result<()> {
    let harnesses = vec![
        HarnessType::LocalTask,
        HarnessType::AcpClient,
        HarnessType::RestTask,
    ];

    let scenario_path = scenarios_dir().join("e2e/my_scenario.yaml");

    let results = run_harness_matrix_test(
        AgentType::MockAgent,
        &harnesses,
        &scenario_path
    ).await?;

    // Verify event parity across harnesses
    assert!(results.has_parity());
    Ok(())
}
```

### Using TestHarness Directly

```rust
use acp_client_runs_scenario::{
    test_harness::{TestHarness, HarnessConfig},
    local_task_harness::LocalTaskHarness,
};

#[tokio::test(flavor = "multi_thread")]
async fn test_with_local_harness() -> anyhow::Result<()> {
    let config = HarnessConfig {
        scenario_path: scenarios_dir().join("e2e/simple_text.yaml"),
        timeout: Duration::from_secs(30),
        working_dir: temp_dir.path().to_path_buf(),
    };

    let mut harness = LocalTaskHarness::new(config).await?;

    let events = harness.send_prompt("Hello, world!").await?;

    // Validate events
    assert!(events.iter().any(|e| matches!(e, TestEvent::Text { .. })));

    harness.cleanup().await?;
    Ok(())
}
```

## Scenario Files

Test scenarios are YAML files that define expected LLM responses and agent behavior.
Located in `tests/scenarios/`:

```
tests/scenarios/
├── e2e/                    # End-to-end test scenarios
│   ├── simple_text.yaml
│   ├── tool_call.yaml
│   └── multi_turn.yaml
├── event-types/            # Event type coverage
│   ├── llm-response-text.yaml
│   ├── tool-use.yaml
│   └── permission-request.yaml
├── basic/                  # Basic functionality
├── terminal/               # Terminal operations
├── permissions/            # Permission flows
└── realistic/              # Complex multi-feature scenarios
```

See `ah-scenario-format` crate for scenario file format documentation.

## Troubleshooting

### Tests Timing Out

Increase timeout in test configuration:

```rust
let config = HarnessConfig {
    timeout: Duration::from_secs(60),  // Increase from default 30s
    ..
};
```

Or set environment variable:

```bash
RUST_TEST_TIME_UNIT=60000 just test-rust-single my_test
```

### Agent Not Found

Ensure you're in the nix dev shell:

```bash
# Enter dev shell
direnv allow
# or
nix develop

# Verify agents available
which mock-agent
which opencode-local
```

### Debug Logging

Enable verbose logging:

```bash
RUST_LOG=debug just test-rust-single my_test
```

### Process Cleanup Issues

If tests leave zombie processes, clean up manually:

```bash
pkill -f "opencode-local"
pkill -f "llm-api-proxy"
pkill -f "mock-agent"
```

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
