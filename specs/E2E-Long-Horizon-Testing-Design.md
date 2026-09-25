# E2E Testing Design for Long-Horizon Task Execution

## Overview

This document describes the design for comprehensive end-to-end testing of the Long-Horizon Task Execution mode. The key challenge is testing a multi-agent orchestration system where agent behavior is inherently non-deterministic. Our solution uses **agent wrapper scripts** that intercept third-party agent invocations and redirect them to the `LlmMockServer` configured with coordinated scenario files.

## Design Goals

1. **Minimal Production Code Impact**: Test infrastructure should not require changes to production agent launching code
2. **Deterministic Agent Behavior**: All agents produce scripted responses from scenario files
3. **Multi-Role Coordination**: Multiple agent roles (Start-Up, Implementation, Coordinator, Reviewer, Supervisor) execute coordinated scenarios
4. **Full Pipeline Testing**: Verify the complete orchestration loop including:
   - Start-Up Agent strategy selection
   - Implementation agent execution
   - Coordinator reviewer selection
   - Review agent feedback
   - Supervisor decision making
5. **Realistic Tool Execution**: Agents make real tool calls that execute on the test filesystem

## Architecture

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│                        E2E TEST ENVIRONMENT                                      │
│                                                                                  │
│  ┌─────────────────────────────────────────────────────────────────────────┐    │
│  │                         Test Orchestrator                                 │    │
│  │  • Sets up test workspace in /AH_test_zfs/test_dataset/                  │    │
│  │  • Configures PATH with agent wrappers                                   │    │
│  │  • Launches LlmMockServer with coordinated scenarios                     │    │
│  │  • Starts REST API server                                                │    │
│  │  • Invokes ah agent start --task-executor agent-harbor                   │    │
│  │  • Collects events and verifies outcomes                                 │    │
│  └──────────────────────────────────────┬──────────────────────────────────┘    │
│                                          │                                       │
│                                          ▼                                       │
│  ┌─────────────────────────────────────────────────────────────────────────┐    │
│  │                      Agent Harbor REST Server                            │    │
│  │  • Receives task creation from loop driver                               │    │
│  │  • Spawns agent sessions (which hit agent wrappers)                      │    │
│  │  • Streams SSE events back to loop driver                                │    │
│  └──────────────────────────────────────┬──────────────────────────────────┘    │
│                                          │                                       │
│            ┌─────────────────────────────┴─────────────────────────┐            │
│            │                                                        │            │
│            ▼                                                        ▼            │
│  ┌──────────────────────┐                              ┌──────────────────────┐ │
│  │  Agent Wrapper        │                              │  LlmMockServer       │ │
│  │  (claude-code-acp)    │ ──────────────────────────▶ │  (multi-role mode)   │ │
│  │                       │         LLM API calls        │                      │ │
│  │  • Intercepts agent   │ ◀────────────────────────── │  • Loads coordinated │ │
│  │    invocation         │         Scripted responses   │    scenario file     │ │
│  │  • Sets LLM API URL   │                              │  • Routes by role    │ │
│  │    to point to mock   │                              │  • Returns scripted  │ │
│  │    server             │                              │    LLM responses     │ │
│  │  • Launches real      │                              └──────────────────────┘ │
│  │    agent binary       │                                                        │
│  └──────────────────────┘                                                        │
│                                                                                  │
│            ┌─────────────────────────────────────────────────────────────────┐  │
│            │                      Test Filesystem                             │  │
│            │  /AH_test_zfs/test_dataset/e2e-long-horizon/                    │  │
│            │  ├── workspace/          # Agent works here                      │  │
│            │  ├── scenarios/          # Role-specific scenario files          │  │
│            │  ├── agent-wrappers/     # Wrapper scripts in PATH               │  │
│            │  └── dumps/              # Evidence capture                      │  │
│            └─────────────────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────────┘
```

## Agent Wrapper Scripts

Agent wrapper scripts are placed in a test-specific `bin/` directory that is prepended to PATH during test execution. When the loop driver or REST server attempts to spawn an agent (e.g., `claude-code-acp`), the wrapper intercepts the call.

### Wrapper Script Design

Each wrapper script:

1. **Receives the original invocation arguments**
2. **Determines the agent role** from environment variables set by the test orchestrator
3. **Configures the agent** to use the `LlmMockServer` instead of the real API
4. **Launches the real agent binary** with modified configuration

```bash
#!/bin/bash
# agent-wrappers/claude-code-acp
#
# Wrapper that redirects Claude Code to use the LlmMockServer
# for deterministic E2E testing

set -euo pipefail

# Test configuration (set by test orchestrator)
PROXY_URL="${AH_E2E_PROXY_URL:-http://localhost:18080}"
ROLE="${AH_E2E_AGENT_ROLE:-implementation}"
REAL_AGENT="${AH_E2E_REAL_CLAUDE_CODE:-/usr/local/bin/claude-code-acp}"

# Configure agent to use proxy
export ANTHROPIC_API_URL="${PROXY_URL}"
export ANTHROPIC_API_KEY="${AH_E2E_API_KEY:-test-key}"

# Pass role to proxy via custom header
export AH_E2E_ROLE="${ROLE}"

# Log wrapper invocation for debugging
if [[ -n "${AH_E2E_DEBUG:-}" ]]; then
    echo "[wrapper] claude-code-acp role=${ROLE} proxy=${PROXY_URL}" >&2
    echo "[wrapper] args: $*" >&2
fi

# Execute real agent
exec "${REAL_AGENT}" "$@"
```

### Supported Agent Wrappers

| Wrapper Script    | Real Binary       | Purpose                                                                     |
| ----------------- | ----------------- | --------------------------------------------------------------------------- |
| `claude-code-acp` | `claude-code-acp` | Claude Code in ACP mode                                                     |
| `codex-acp`       | `codex-acp`       | Codex in ACP mode                                                           |
| `opencode-local`  | `opencode-local`  | OpenCode local agent                                                        |
| `mock-agent`      | `mock-agent`      | `AcpScenarioPlaybackAgent` / `TuiScenarioPlayer` (reads scenarios directly) |

## Coordinated Scenario Files

Unlike single-agent scenarios, long-horizon testing requires **coordinated scenarios** where multiple agent roles participate in a scripted interaction.

### Multi-Role Scenario Format

```yaml
# scenarios/full-loop-test.yaml
#
# Coordinated scenario for testing the complete long-horizon loop

meta:
  name: full-loop-implementation-review-supervisor
  description: Tests ONE-OFF -> Implementation -> Coordinator -> Review -> Supervisor flow
  expected_iterations: 1
  expected_outcome: development_complete

# Role-specific scenarios
roles:
  startup_agent:
    api_style: anthropic
    turns:
      - prompt_contains: 'Analyze this task'
        response:
          content: |
            Based on my analysis, this is a simple task that can be completed in one session.
            I recommend the ONE-OFF strategy.
          tool_calls: []
          stop_reason: end_turn
        # Structured output for strategy selection
        structured_output:
          strategy: ONE_OFF
          reasoning: 'Simple task with clear requirements'

  implementation:
    api_style: anthropic
    turns:
      - prompt_contains: 'Implement'
        response:
          content: "I'll create the hello.py file with the requested function."
          tool_calls:
            - name: write_file
              arguments:
                path: 'src/hello.py'
                content: |
                  def greet(name: str) -> str:
                      return f"Hello, {name}!"
          stop_reason: tool_use

      - prompt_contains: 'Tool result'
        response:
          content: 'File created successfully. The task is complete.'
          tool_calls: []
          stop_reason: end_turn

  coordinator:
    api_style: anthropic
    turns:
      - prompt_contains: 'Review the implementation'
        response:
          content: |
            The implementation looks straightforward. I recommend a basic code review.
          tool_calls: []
          stop_reason: end_turn
        structured_output:
          outcome: request_reviews
          reviewers:
            - type: code_quality
              priority: low

  reviewer_code_quality:
    api_style: anthropic
    turns:
      - prompt_contains: 'Review the code'
        response:
          content: |
            The code is clean and follows best practices. No issues found.
          tool_calls: []
          stop_reason: end_turn
        structured_output:
          fixes_applied: []
          blocking_issues: []
          warnings: []
          verdict: approved

  supervisor:
    api_style: anthropic
    turns:
      - prompt_contains: 'Evaluate'
        response:
          content: |
            All deliverables complete. Tests pass. Development complete.
          tool_calls: []
          stop_reason: end_turn
        structured_output:
          decision: DEVELOPMENT_COMPLETE
          reasoning: 'All tests pass, code quality approved'

# Expected events for verification
expected_events:
  - type: session_started
    role: startup_agent
  - type: strategy_selected
    strategy: ONE_OFF
  - type: session_started
    role: implementation
  - type: tool_use
    name: write_file
  - type: session_completed
    role: implementation
  - type: session_started
    role: coordinator
  - type: reviewers_selected
    count: 1
  - type: session_started
    role: reviewer_code_quality
  - type: session_completed
    role: reviewer_code_quality
  - type: session_started
    role: supervisor
  - type: decision
    value: DEVELOPMENT_COMPLETE
```

### LlmMockServer Multi-Role Mode

The `LlmMockServer` is extended with a **multi-role mode** that:

1. **Loads the coordinated scenario file** at startup
2. **Determines the current role** from the request context (via custom header or API key pattern)
3. **Routes requests** to the appropriate role's scenario
4. **Maintains turn state** per role independently

```
# LlmMockServer startup for multi-role testing
ah llm-proxy start \
    --mode coordinated \
    --scenario scenarios/full-loop-test.yaml \
    --port 18080
```

### Role Identification

The mock server identifies the role via one of these mechanisms:

1. **Custom HTTP Header**: `X-AH-E2E-Role: implementation`
2. **API Key Pattern**: API keys like `test-key-startup` or `test-key-implementation`
3. **Session ID Mapping**: Mock server maintains a map of session IDs to roles

## Test Orchestrator

The test orchestrator is a Rust test harness that manages the complete E2E test lifecycle.

### Test Setup

```rust
// tests/e2e-tests/task-executor-integration/src/orchestrator.rs

pub struct LongHorizonTestOrchestrator {
    workspace_dir: PathBuf,
    proxy_handle: ProxyHandle,
    server_handle: ServerHandle,
    scenario: CoordinatedScenario,
}

impl LongHorizonTestOrchestrator {
    /// Set up the E2E test environment
    pub async fn setup(scenario_path: &Path) -> Result<Self> {
        // 1. Create test workspace in safe location
        let workspace_dir = create_test_workspace("/AH_test_zfs/test_dataset/e2e-long-horizon")?;

        // 2. Load and parse coordinated scenario
        let scenario = CoordinatedScenario::load(scenario_path)?;

        // 3. Install agent wrappers to PATH
        install_agent_wrappers(&workspace_dir)?;

        // 4. Start LlmMockServer in coordinated mode
        let proxy_handle = start_proxy_coordinated(&scenario).await?;

        // 5. Start REST API server
        let server_handle = start_rest_server(&workspace_dir).await?;

        Ok(Self {
            workspace_dir,
            proxy_handle,
            server_handle,
            scenario,
        })
    }

    /// Execute the long-horizon task and collect events
    pub async fn run_task(&self, prompt: &str) -> Result<TaskExecutionResult> {
        // Set up environment for agent wrappers
        let env = self.build_wrapper_env();

        // Launch task with agent-harbor executor
        let task_id = self.create_task(prompt, &env).await?;

        // Collect SSE events until completion
        let events = self.collect_events(task_id).await?;

        Ok(TaskExecutionResult { task_id, events })
    }

    /// Verify the execution matched expected outcomes
    pub fn verify(&self, result: &TaskExecutionResult) -> Result<()> {
        // Check events match expected sequence
        self.verify_event_sequence(&result.events)?;

        // Check workspace state
        self.verify_workspace_state()?;

        // Check strategy selection
        self.verify_strategy_selection(&result.events)?;

        Ok(())
    }
}
```

### Test Execution Flow

```rust
#[tokio::test]
async fn test_long_horizon_one_off_complete_flow() {
    // Setup
    let orchestrator = LongHorizonTestOrchestrator::setup(
        Path::new("scenarios/full-loop-test.yaml")
    ).await.unwrap();

    // Execute
    let result = orchestrator.run_task(
        "Create a hello.py file with a greet function"
    ).await.unwrap();

    // Verify
    orchestrator.verify(&result).unwrap();

    // Additional assertions
    assert!(result.events.iter().any(|e|
        matches!(e, TestEvent::Decision { value } if value == "DEVELOPMENT_COMPLETE")
    ));

    // Verify file was created
    let hello_py = orchestrator.workspace_dir.join("src/hello.py");
    assert!(hello_py.exists());
    assert!(std::fs::read_to_string(&hello_py)?.contains("def greet"));

    // Cleanup
    orchestrator.cleanup().await;
}
```

## Test Categories

### Category 1: Strategy Selection Tests

Test that the Start-Up Agent selects appropriate strategies:

| Test Name                      | Prompt Pattern              | Expected Strategy |
| ------------------------------ | --------------------------- | ----------------- |
| `e2e_one_off_simple_fix`       | "Fix typo in README"        | ONE_OFF           |
| `e2e_planning_multi_step`      | "Implement auth with tests" | PLANNING          |
| `e2e_research_novel_tech`      | "Build WebAuthn support"    | RESEARCH          |
| `e2e_custom_loop_bug_hunt`     | "Find all bugs"             | CUSTOM            |
| `e2e_spec_writing_new_product` | "Design a billing system"   | SPEC_WRITING      |

### Category 2: Loop Iteration Tests

Test that the loop correctly iterates through phases:

| Test Name                    | Scenario                      | Expected Phases                                       |
| ---------------------------- | ----------------------------- | ----------------------------------------------------- |
| `e2e_single_iteration_pass`  | Code passes first time        | impl -> coord -> review -> super -> complete          |
| `e2e_review_finds_issue`     | Reviewer requests fix         | impl -> coord -> review -> super -> impl -> ...       |
| `e2e_supervisor_new_review`  | Supervisor requests re-review | ... -> review -> super -> review -> super -> complete |
| `e2e_max_iterations_reached` | Loop hits limit               | ... -> super -> max_iterations_exceeded               |

### Category 3: Error Handling Tests

Test error recovery and edge cases:

| Test Name                  | Scenario                  | Expected Behavior                     |
| -------------------------- | ------------------------- | ------------------------------------- |
| `e2e_agent_crash_recovery` | Agent process crashes     | Retry with new session                |
| `e2e_proxy_timeout`        | LLM API timeout           | Exponential backoff, eventual failure |
| `e2e_workspace_conflict`   | Merge conflict in reviews | Flag for human intervention           |
| `e2e_validation_failure`   | Agent output invalid JSON | Follow-up message requesting fix      |

### Category 4: Feedback Integration Tests

Test human feedback mechanisms:

| Test Name                | Scenario             | Expected Behavior             |
| ------------------------ | -------------------- | ----------------------------- |
| `e2e_feedback_requested` | Agent requests input | Feedback queued, loop paused  |
| `e2e_feedback_responded` | User provides answer | Feedback delivered to session |
| `e2e_feedback_timeout`   | Feedback expires     | Task continues with default   |

## CI Integration

### Test Execution in CI

```yaml
# .github/workflows/e2e-long-horizon.yml

e2e-long-horizon:
  runs-on: ubuntu-latest
  timeout-minutes: 30

  steps:
    - name: Setup test filesystem
      run: just create-test-filesystem

    - name: Run E2E tests
      run: |
        just test-e2e-long-horizon
      env:
        AH_E2E_TIMEOUT: 300s
        AH_E2E_LOG_LEVEL: debug

    - name: Upload test artifacts
      if: failure()
      uses: actions/upload-artifact@v3
      with:
        name: e2e-long-horizon-logs
        path: /AH_test_zfs/test_dataset/e2e-long-horizon/dumps/
```

### Test Timeouts

Long-horizon tests may take significant time due to multiple agent sessions:

| Test Category        | Typical Duration | Timeout |
| -------------------- | ---------------- | ------- |
| Strategy selection   | 5-10s            | 30s     |
| Single iteration     | 30-60s           | 120s    |
| Multi-iteration loop | 2-5 min          | 10 min  |
| Full complex task    | 5-15 min         | 30 min  |

## Evidence Capture

All test runs capture comprehensive evidence for debugging:

```
dumps/<timestamp>_<test_name>/
├── test-config.json              # Test configuration
├── scenario.yaml                 # Coordinated scenario used
├── proxy-logs.jsonl              # LlmMockServer request/response log
├── server-logs.jsonl             # REST server logs
├── loop-driver-logs.jsonl        # TypeScript loop driver logs
├── sessions/
│   ├── sess-001-startup/
│   │   ├── role.txt              # Agent role
│   │   ├── prompt.txt            # Full prompt sent
│   │   ├── transcript.jsonl      # ACP message log
│   │   └── result.json           # Session outcome
│   ├── sess-002-implementation/
│   └── ...
├── workspace-before.tar.gz       # Workspace at test start
├── workspace-after.tar.gz        # Workspace at test end
├── events.jsonl                  # All SSE events received
└── SUMMARY.md                    # Auto-generated test summary
```

## Iterative Development Approach

Given the complexity of this testing infrastructure, we recommend iterative development:

### Phase 1: Basic Infrastructure

1. Create agent wrapper script template
2. Implement `LlmMockServer` multi-role mode
3. Create test orchestrator skeleton
4. Implement single strategy selection test

### Phase 2: Single Role Testing

1. Test Start-Up Agent with ONE-OFF scenario
2. Test Implementation Agent isolation
3. Test Coordinator isolation
4. Verify each role works independently

### Phase 3: Loop Testing

1. Test simple pass-through loop (all agents succeed)
2. Test iteration (reviewer finds issue, implementation retries)
3. Test supervisor decisions (CONTINUE, NEW_REVIEW, COMPLETE)

### Phase 4: Edge Cases

1. Error handling scenarios
2. Timeout scenarios
3. Feedback integration
4. CI pipeline validation

## Related Documentation

- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) - Main specification
- [Long-Horizon-Loop-Driver.plan.org](../milestones/Long-Horizon-Loop-Driver.plan.org) - Implementation status
- [acp-client-runs-scenario/ACP-Scenario-Test-Design.md](../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md) - E2E test infrastructure design
- [Task-Executor-Integration.plan.org](../milestones/Task-Executor-Integration.plan.org) - Integration milestones
