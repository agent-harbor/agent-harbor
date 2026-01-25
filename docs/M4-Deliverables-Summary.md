# M4 Command Tracing Deliverables Summary

## Completed Work

### 1. Rich Demonstration Scenario ✓

**File**: `tests/scenarios/e2e/m4_command_tracing_demo.yaml`

A comprehensive scenario demonstrating all M4 command tracing features:

#### Scenarios Covered

1. **Simple Command Execution** (S1)
   - Success and failure tracking
   - Exit code capture

2. **Child Process Spawning** (S13)
   - Parent spawning 3 concurrent children
   - Process tree tracking
   - Wait for all children completion

3. **Shell Pipeline Execution** (S4)
   - Multi-stage pipeline: `echo | grep | sort | head`
   - Individual process visibility in pipeline

4. **Python Interpreter Tracking** (S14)
   - Python script spawning shell subprocess
   - Python script spawning echo subprocess
   - Subprocess.run() tracking

5. **Nested Shell Execution** (S14)
   - 3 levels of shell nesting
   - bash -c chains

6. **Mixed Success/Failure Handling**
   - Error recovery with `||`
   - Continuation after failures

7. **Large Output Capture** (S4)
   - 50 lines of output
   - Streaming and chunking demonstration

#### How to Test

```bash
# Using just helper
just manual-test-agent-start \
  --agent acp \
  --acp-agent-cmd "mock-agent --scenario tests/scenarios/e2e/m4_command_tracing_demo.yaml" \
  --agent-ui-style ah

# Direct invocation
ah agent start \
  --agent acp \
  --acp-agent-cmd "mock-agent --scenario tests/scenarios/e2e/m4_command_tracing_demo.yaml" \
  --agent-ui-style ah
```

**Expected Output**:

- Agent Activity TUI displays ToolUse/ToolResult events for each command
- Scenario completes with summary message
- All 7 scenarios execute successfully

### 2. Production Integration Design ✓

**File**: `docs/M4-Command-Tracing-Integration-Design.md`

Complete architectural design for integrating CommandTraceBridge into production ACP flow.

#### Key Design Decisions

**Shim Discovery (Unified Approach)**:

- **Single `find_installed_shim()` function** handles all contexts:
  - Development builds: Searches `target/<profile>/deps/` when exe in target directory
  - Testing: Relies on Justfile pre-building shim
  - Production: Searches alongside exe and system lib paths
  - **NEVER invokes build tools** in any context

- **Search order**:
  1. `AH_COMMAND_TRACE_SHIM` env var (explicit override)
  2. Development detection: if exe in `target/debug/` or `target/release/`, search `./deps/`
  3. Production: search same directory as exe
  4. Production: search system lib paths (`/usr/lib`, `/usr/local/lib`, etc.)
  5. Graceful fallback: return `None`, log debug message

- **Test infrastructure** (separate, specialized):
  - `ah-command-trace-e2e-tests::find_shim_path()` can auto-build
  - Only used in test utilities that explicitly need this behavior
  - NOT used in production code paths

- **Justfile**: Already correctly builds shim upfront
  - `CARGO_BUILD_AH_COMMAND_TRACE_SHIM` defined (line 47)
  - Included in `CARGO_BUILD_RUST_TEST_BINARIES` (line 73)

**Integration Architecture**:

```
ah agent start --task-manager-socket /path
  ↓
ah tui acp-client --task-manager-socket /path
  ↓
if task_manager_socket.is_some():
  ↓
  find_installed_shim() → Option<PathBuf>
  ↓ (if Some)
  Start CommandTraceBridge
  ↓
  Get shim_environment_vars()
  ↓
  Pass env vars to agent spawn
  ↓
  Agent runs under shim
    ├→ ACP events (ToolUse/ToolResult)
    └→ Command trace events (CommandStart/Chunk/End)
  ↓
  Forward both to task_manager_socket
```

**Required Code Changes**:

1. `agent_init.rs`: Add `env_vars: Vec<(String, String)>` to `AgentInitConfig`
2. `acp_session.rs`: Add `agent_env_vars` to `AcpSessionConfig`
3. `tui_session.rs`: Add `agent_env_vars` to `TuiSessionConfig`
4. `acp_client.rs`: Add:
   - `find_installed_shim()` - production shim discovery
   - `setup_command_tracing()` - start CommandTraceBridge
   - `spawn_command_trace_forwarder()` - forward events to socket

**Backward Compatibility**:

- Command tracing only activates when:
  - `--task-manager-socket` is provided
  - Shim is found in installation paths
- If shim not found: log debug message, continue without command tracing
- Existing ACP sessions unaffected

**Benefits**:

- Fine-grained process visibility (every exec, not just high-level tools)
- Pipeline transparency (individual processes visible)
- Interpreter tracking (Python/Ruby/etc. subprocesses)
- Test infrastructure reuse (proven in M4 E2E tests)
- Unified event stream (CommandTrace + ACP events)

## Next Steps (Implementation)

### Phase 1: Configuration Plumbing

1. Add `env_vars` field to `AgentInitConfig`
2. Add `agent_env_vars` field to `AcpSessionConfig`
3. Add `agent_env_vars` field to `TuiSessionConfig`
4. Wire through: `TuiSessionConfig` → `AcpSessionConfig` → `AgentInitConfig` → `Command::new()`

### Phase 2: Command Tracing Setup

1. Implement `find_installed_shim()` in `acp_client.rs`
2. Implement `setup_command_tracing()` to start CommandTraceBridge
3. Implement `spawn_command_trace_forwarder()` to forward events
4. Add cleanup logic to shutdown bridge

### Phase 3: Testing

1. Manual test with demonstration scenario:

   ```bash
   ah agent start \
     --agent acp \
     --acp-agent-cmd "mock-agent --scenario tests/scenarios/e2e/m4_command_tracing_demo.yaml" \
     --agent-ui-style ah \
     --task-manager-socket /tmp/test.sock
   ```

2. Verify CommandStart/Chunk/End events flow to socket

3. Create integration test in `crates/ah-agents/tests/command_trace_integration.rs`

### Phase 4: Documentation

1. Update `specs/Public/ACP.md` with command tracing section
2. Update scenario playback guide with command tracing info
3. Add troubleshooting guide for shim not found scenarios

## Installation Notes (For Package Maintainers)

When packaging Agent Harbor for distribution:

1. **Include the shim library**:
   - Build: `cargo build --release -p ah-command-trace-shim`
   - Location: `target/release/deps/libah_command_trace_shim.{so,dylib}`
   - Install: Place alongside `ah` binary OR in system lib directory

2. **Optional environment variable**:
   - `AH_COMMAND_TRACE_SHIM=/custom/path/to/shim.so`
   - Allows users to override shim location

3. **Graceful degradation**:
   - If shim not installed: command tracing disabled
   - Core ACP functionality unaffected
   - Debug log message explains why command tracing is unavailable

## Files Created

1. `tests/scenarios/e2e/m4_command_tracing_demo.yaml` (comprehensive demonstration scenario)
2. `docs/M4-Command-Tracing-Integration-Design.md` (integration architecture and design)
3. `docs/M4-Deliverables-Summary.md` (this file)

## Key Corrections Made

- ❌ **Initial mistake**: Suggested using `find_shim_path()` from test infrastructure in production
- ✅ **Corrected**: Production uses separate `find_installed_shim()` that never invokes build tools
- ✅ **Enhanced**: Unified `find_installed_shim()` handles development builds, tests, AND production
  - Development: Detects `target/debug/` or `target/release/`, searches `./deps/`
  - Production: Searches alongside exe and system lib paths
  - All contexts: Graceful fallback if shim not found
- ✅ **Clarified**: Test infrastructure (`find_shim_path()`) is separate and only for specialized test utilities
- ✅ **Verified**: Justfile already builds shim correctly for test suite
