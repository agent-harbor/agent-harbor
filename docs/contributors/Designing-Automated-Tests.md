# Designing Automated Tests

Test at the lowest layer first. This document maps Agent Harbor's subsystems to their testing infrastructure.

## Shared Infrastructure

### Scenario Format

YAML timeline format used across TUI, WebUI, mock server, ACP harnesses, and LLM API Proxy.

**Location:** `tests/scenarios/`, component-specific dirs

**Spec:** [Scenario-Format.md](../../specs/Public/Scenario-Format.md)

```yaml
timeline:
  - at: 0s
    action: user_clicks
    target: go_button
  - at: 1.5s
    event: api_response
    endpoint: POST /api/v1/tasks
    body: { session_id: 'session-123' }
  - at: 3s
    assertion:
      check: sessions.length == 1
```

### Mock Agent

**Binary:** `mock-agent` in `crates/mock-agent/`

ACP-compliant agent that provides deterministic behavior from scenario files.

**Architecture Note - ACP Server Role:**

Mock-agent operates as an **ACP server/agent** - it tells the ACP client what to do:

```
  Mock-Agent (ACP Server)              ACP Client (executes operations)
  =====================               ================================
  Reads scenario file                 Receives ACP requests
  Sends ACP requests:                 Executes them on real filesystem:
    "writeTextFile X"         →         Actually writes file X
    "terminal/create cmd"     →         Actually runs command
    "requestPermission"       →         Prompts for permission
```

**Key insight:** When mock-agent's scenario includes file edits or terminal commands,
the **ACP client** (REST server, LocalTaskManager, etc.) actually executes those
operations. The effects are REAL, making these true E2E tests.

**Two usage modes:**

1. **With LLM API Proxy:** Real agents connect to proxy, proxy returns scripted LLM responses
2. **Direct:** `mock-agent --scenario path.yaml` reads scenarios directly (no proxy needed)

In both modes, the ACP client that connects to mock-agent executes real operations.

### Test Catalog

**Tool:** `cargo-test-catalog` in `crates/cargo-test-catalog/`

**Guide:** [test_catalog.md](../webui-testing/test_catalog.md)

Discovers Rust tests by parsing doc comments for metadata (`@tag`, `@spec`). Use this to find existing tests before writing new ones.

```bash
# List all tests with summaries
just list-test-catalog

# Filter by tag
just list-test-catalog --tag auth
just list-test-catalog --tag agentfs

# Show statistics
just stats-test-catalog

# Generate nextest filter for tagged tests
cargo nextest run -E "$(cargo test-catalog nextest-filter --tag smoke)"
```

**Test documentation format:**

```rust
/// Verifies branch binding prevents concurrent modifications.
///
/// Validates specs/AgentFS/Control-Plane.md#R4.1 (Branch Binding Semantics).
///
/// @tag agentfs
/// @tag integration
/// @spec specs/AgentFS/Control-Plane.md#R4.1
#[test]
fn test_branch_binding_mutual_exclusion() { }
```

**Quick discovery alternatives:**

```bash
# Find tests by name pattern
rg "fn test_.*snapshot" --type rust

# List test files in a crate
ls crates/agentfs-core/tests/

# List all test names (no metadata)
cargo test -p agentfs-core -- --list
```

## E2E Test Suites

**Location:** `tests/e2e-tests/`

Six test suites covering agent integration, delivery mechanisms, and third-party agent behavior.

### acp-client-runs-scenario (Main E2E Harness)

**Design doc:** [E2E-Test-Design.md](../../tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md)

Tests mock **only the LLM** via LLM API Proxy. Everything else runs for real: agent binaries, tool execution, filesystem operations.

**What it tests:**

| Category            | Test files                                                                          | Coverage                                     |
| ------------------- | ----------------------------------------------------------------------------------- | -------------------------------------------- |
| Agent integration   | `opencode_integration.rs`, `codex_integration.rs`                                   | Real agents with LLM API Proxy               |
| Delivery mechanisms | `acp_harness_tests.rs`, `local_task_harness_tests.rs`, `rest_task_harness_tests.rs` | AcpClient, LocalTaskManager, REST+SSE        |
| REST server         | `live_access_point.rs`, `rest_workspace_modes.rs`, `rest_task_tool_execution.rs`    | Full REST API with real agents               |
| Session writers     | `opencode_session_writer.rs`, `codex_session_writer.rs`, `goose_session_writer.rs`  | Third-party agent output parsing             |
| Native TUI parsing  | `native_tui_harness_tests.rs`, `native_tui_parity.rs`, `opencode_native_tui.rs`     | Terminal output → structured events          |
| API translation     | `live_api_styles.rs`, `live_translation.rs`                                         | OpenAI/Anthropic format conversion           |
| Matrix tests        | `matrix_*.rs`                                                                       | Same scenario across all agents              |
| Harness parity      | `matrix_harness_parity.rs`                                                          | Event consistency across delivery mechanisms |

**Three delivery harnesses:**

| Harness            | Tests                   | Agent spawning                    |
| ------------------ | ----------------------- | --------------------------------- |
| `AcpClientHarness` | Direct ACP JSON-RPC     | Real agents via LLM API Proxy     |
| `LocalTaskHarness` | LocalTaskManager socket | `mock-agent` via `ah agent start` |
| `RestTaskHarness`  | REST API + SSE          | Scenario playback (no real agent) |

**Agent quirks documented in matrix tests:**

| Agent    | Quirk                                                    |
| -------- | -------------------------------------------------------- |
| OpenCode | Returns `EndTurn` instead of `Cancelled` on cancellation |
| OpenCode | Does not emit `CurrentModeUpdate` notifications          |

### Other E2E Suites

| Suite                        | Location                                      | Purpose                                                |
| ---------------------------- | --------------------------------------------- | ------------------------------------------------------ |
| `agent-activity-integration` | Deterministic helper binaries for TUI testing | `test-exit`, `test-output`, `test-child-spawner`, etc. |
| `task-executor-integration`  | Long-horizon task execution                   | Strategy selection, native vs agent-harbor comparison  |
| `native-tui-mode`            | Native TUI mode tests                         | Terminal capture without Agent Harbor UI               |
| `claude-code-fork`           | Claude Code forking behavior                  | Fork-specific test cases                               |
| `ask-expert-integration`     | Ask-expert command tests                      | Expert query flows                                     |

## TUI Testing

**Location:** `crates/ah-tui/`

**Spec:** [TUI-Testing-Architecture.md](../../specs/Public/TUI-Testing-Architecture.md)

### Architecture

MVVM separation enables testing without rendering:

- **Model:** Domain state, no I/O. Test with `update(msg)` calls.
- **ViewModel:** Presentation state derived from Model. Test state derivations.
- **View:** Ratatui rendering from `&ViewModel`. Test with `TestBackend`.

### Key Techniques

**Fake time:** `#[tokio::test(start_paused = true)]` + `time::advance()`

**Golden snapshots:** Ratatui `TestBackend` → buffer serialization → insta comparison

**Scenario runner:** Loads YAML, injects keys/events, advances time, captures snapshots

```rust
// Example step execution
for step in scenario.steps {
    match step {
        Step::Key(key) => runtime.inject_key(key),
        Step::Sse(event) => runtime.inject_sse(event),
        Step::Snapshot(label) => runtime.capture_golden(label),
        Step::AssertVM(check) => runtime.assert_viewmodel(check),
    }
    runtime.step(); // Single deterministic update + draw
}
```

### Commands

```bash
just run-mock-tui-dashboard                    # Synthetic data
just manual-test-tui --repo NAME --fs TYPE     # Real TUI with test repo
```

## WebUI Testing

**Location:** `webui/app/src/` (unit), `webui/e2e-tests/` (E2E)

**Docs:** `docs/webui-testing/`

### Layers

| Layer        | Location                 | Framework          | What it tests                      |
| ------------ | ------------------------ | ------------------ | ---------------------------------- |
| Service unit | `src/services/*.test.ts` | Vitest             | Clock, ApiClient, SSEManager       |
| Store unit   | `src/state/__tests__/`   | Vitest + TestClock | LiveStore logic with mock services |
| Scenario     | `src/test/__tests__/`    | Vitest + YAML      | Multi-step flows with fake time    |
| E2E          | `e2e-tests/tests/`       | Playwright         | Real browser behavior              |

### Effect.ts TestClock

Deterministic async testing - no real delays:

```typescript
store.updateDraftLocal('draft1', { prompt: 'Hello' });
clock.advance(600); // Instant
await clock.flush();
expect(store.getDraft('draft1')?.saveState).toBe('saved');
```

### Mock Server Isolation

Each E2E test gets unique `tenant_id` for parallel execution:

```typescript
const context = mockServer.createTestContext('my-test');
await context.setSessionsState([{ id: 'session-1', status: 'running' }]);
await page.goto(`/?${context.getQueryParams()}`);
```

### Commands

```bash
just webui-test-unit       # <10s
just webui-test-scenario   # <30s
just webui-test-e2e        # <2min
just webui-test-all
```

## AgentFS Testing

**Location:** `crates/agentfs-*`

### Unit Tests

`agentfs-core`: VFS operations, CoW logic, snapshot/branch handling

### POSIX Conformance

**Tool:** pjdfstest (third-party, requires sudo)

**Guide:** [PJDFSTest-Guide.md](../PJDFSTest-Guide.md)

```bash
just test-pjdfstest-suite              # Full suite
just pjdfs-cat chmod                   # Single category
just pjdfs-file tests/chmod/00.t       # Single test file
```

**Categories:** chflags, chmod, chown, ftruncate, granular, link, mkdir, mkfifo, mknod, open, posix_fallocate, rename, rmdir, symlink, truncate, unlink, utimensat

## CLI Testing

**Location:** `crates/ah-cli/`

**Spec:** [Testing-Architecture.md](../../specs/Public/Testing-Architecture.md)

### Hidden Test Flag

`--agent=mock` launches mock-agent instead of real agent. Not shown in help.

`--agent-flags "..."` forwards args to agent binary.

### Terminal Capture

vt100 parser + insta golden snapshots. Mock agent calls test-executor RPC at labeled moments:

```
POST /snapshot { label: "after_branch_created" }
```

### Verification Matrix (from spec)

| Test Group | What it verifies                                                                       |
| ---------- | -------------------------------------------------------------------------------------- |
| TA-1       | In-place local mode, task files, metadata commits, editor flow, non-interactive guards |
| TA-2       | `--working-copy` and `--fs-snapshots` resolution                                       |
| TA-3       | Remote mode with mock API server                                                       |

## Electron GUI Testing

**Location:** `electron-app/tests/`

**Guide:** [running-gui-tests.md](running-gui-tests.md)

### Backends

| Target                            | Backend                                     |
| --------------------------------- | ------------------------------------------- |
| `electron-test-unit`              | None (fast)                                 |
| `electron-test-mock`              | Rust mock server with scenario playback     |
| `electron-test-integration`       | Minimal Node.js mock (`webui/mock-server/`) |
| `manual-test-electron-production` | `ah webui` (real stack)                     |

## Rust Crate Tests

### Locations

- **Unit:** `crates/<name>/src/` with `#[cfg(test)]`
- **Crate integration:** `crates/<name>/tests/`
- **Cross-crate:** `tests/integration/`, `tests/acceptance/`

### Commands

```bash
just test-rust                      # All Rust tests
just test-rust-single <test_name>   # Single test (faster iteration)
```

### Test Output Convention

From CLAUDE.md:

- Each test creates unique log file
- On success: minimal output
- On failure: print log path and size (preserve AI context budget)

`just test-rust` (based on `cargo nextest`) already satisfied this guideline very well without any special provisions in the code.

## Component → Test Location Quick Reference

| Component         | Unit Tests                         | Integration/E2E                              |
| ----------------- | ---------------------------------- | -------------------------------------------- |
| `ah-core`         | `crates/ah-core/src/`              | `tests/integration/`                         |
| `ah-tui`          | `crates/ah-tui/src/`               | `crates/ah-tui/tests/` (golden)              |
| `ah-cli`          | `crates/ah-cli/src/`               | `tests/` (vt100 capture)                     |
| `agentfs-core`    | `crates/agentfs-core/src/`         | pjdfstest                                    |
| `ah-rest-server`  | `crates/ah-rest-server/src/`       | `crates/ah-rest-server/tests/`               |
| WebUI stores      | `webui/app/src/state/__tests__/`   | -                                            |
| WebUI services    | `webui/app/src/services/*.test.ts` | -                                            |
| WebUI E2E         | -                                  | `webui/e2e-tests/tests/`                     |
| Agent integration | -                                  | `tests/e2e-tests/acp-client-runs-scenario/`  |
| Task executor     | -                                  | `tests/e2e-tests/task-executor-integration/` |
