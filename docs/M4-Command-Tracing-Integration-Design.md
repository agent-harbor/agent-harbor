# M4 Command Tracing Integration Design

## Goal

Integrate CommandTraceBridge into the production ACP flow so that fine-grained command tracing events (CommandStart, CommandChunk, CommandEnd) flow through to the task manager socket when running ACP agents.

## Current Architecture

### Test Infrastructure (M4 E2E Tests)

```
Real Command Execution
  ↓ (LD_PRELOAD shim)
Command Trace Shim (ah-command-trace-shim.so/dylib)
  ↓ (Unix socket)
CommandTraceServer
  ↓ (event conversion)
CommandTraceBridge
  ↓ (broadcast channel)
SessionEvent::CommandStart/Chunk/End
  ↓
ViewModel (tests only)
```

### Production ACP Flow (Current)

```
ah agent start --agent acp --acp-agent-cmd "mock-agent ..." --task-manager-socket /path
  ↓
AcpAgent::prepare_launch()
  ↓
ah tui acp-client --acp-agent-cmd "..." --task-manager-socket /path
  ↓
run_acp_client()
  ↓
TuiAcpSession::new() → AcpAgentSession::new()
  ↓
spawn_and_initialize() → Command::new(agent_binary).spawn()
  ↓
ACP Agent (e.g., mock-agent)
  ↓ (stdout JSON-RPC)
SessionUpdate events
  ↓ (parsing)
SessionEvent::ToolUse/ToolResult
  ↓ (--task-manager-socket)
TaskManager or TUI
```

## Proposed Integration

### Architecture with CommandTraceBridge

```
ah agent start --agent acp --acp-agent-cmd "mock-agent ..." --task-manager-socket /path
  ↓
AcpAgent::prepare_launch()
  ↓ (passes --task-manager-socket)
ah tui acp-client --acp-agent-cmd "..." --task-manager-socket /path
  ↓
run_acp_client()
  ↓ (detects task_manager_socket is set)
START CommandTraceBridge
  ↓ (listens on Unix socket for shim protocol)
  ↓ (emits SessionEvent::CommandStart/Chunk/End)
TuiAcpSession::new() → AcpAgentSession::new()
  ↓ (with shim environment variables)
spawn_and_initialize()
  ↓ (Command::new().envs(shim_vars).spawn())
ACP Agent (under shim)
  ├→ (stdout JSON-RPC) → SessionUpdate events → SessionEvent::ToolUse/ToolResult
  └→ (when executing commands)
      ↓ (LD_PRELOAD captures exec/write calls)
    Command Trace Shim
      ↓ (Unix socket protocol)
    CommandTraceServer
      ↓
    CommandTraceBridge
      ↓
    SessionEvent::CommandStart/Chunk/End
  ↓ (both event streams)
Forward to task_manager_socket
  ↓
TaskManager or TUI
```

### Implementation Steps

#### 1. Extend Configuration Types

**File**: `crates/ah-agents/src/agent_init.rs`

Add optional environment variables parameter to `spawn_and_initialize()`:

```rust
pub struct AgentInitConfig {
    pub protocol_version: u32,
    pub client_capabilities: Value,
    pub request_id: Option<i64>,
    pub env_vars: Vec<(String, String)>,  // NEW
}

pub async fn spawn_and_initialize(
    command: &AcpLaunchCommand,
    config: &AgentInitConfig,
) -> Result<AgentInitResult> {
    let mut child = Command::new(&command.binary)
        .args(&command.args)
        .envs(config.env_vars.iter().cloned())  // NEW
        .stdin(std::process::Stdio::piped())
        ...
}
```

**File**: `crates/ah-agents/src/acp_session.rs`

Add command trace configuration to `AcpSessionConfig`:

```rust
#[derive(Debug, Clone)]
pub struct AcpSessionConfig {
    ...existing fields...

    /// Optional environment variables to pass to the agent subprocess
    pub agent_env_vars: Vec<(String, String)>,  // NEW
}
```

Pass env_vars through to `spawn_and_initialize()` in `AcpAgentSession::start()`.

#### 2. Integrate CommandTraceBridge in acp_client.rs

**File**: `crates/ah-tui/src/acp_client.rs`

Add command trace setup when `task_manager_socket` is set:

```rust
// At the top, add imports
use ah_agents::command_trace_bridge::{CommandTraceBridge, CommandTraceBridgeConfig, shim_environment_vars};
use tempfile::TempDir;

pub async fn run_acp_client(config: AcpClientConfig) -> Result<()> {
    // NEW: Command tracing setup
    let (command_trace_bridge, shim_env_vars, _trace_temp_dir) =
        if config.task_manager_socket.is_some() {
            setup_command_tracing().await?
        } else {
            (None, Vec::new(), None)
        };

    // ... existing session config code ...

    let mut session_config = TuiSessionConfig::builder()
        .agent_command(config.acp_command.clone())
        // ... other config ...
        .agent_env_vars(shim_env_vars)  // NEW: pass shim env vars
        .build();

    let mut session = TuiAcpSession::new(session_id.clone(), session_config)?;
    session.start().await?;

    // NEW: Subscribe to command trace events
    let command_trace_forwarder = if let (Some(bridge), Some(socket_path)) =
        (&command_trace_bridge, &config.task_manager_socket) {
        spawn_command_trace_forwarder(
            bridge,
            socket_path.to_string_lossy().to_string(),
            session_id.clone(),
        ).await
    } else {
        None
    };

    // ... existing event loop ...

    // NEW: Cleanup
    if let Some(bridge) = command_trace_bridge {
        bridge.shutdown().await;
    }
}

async fn setup_command_tracing() -> Result<(
    Option<CommandTraceBridge>,
    Vec<(String, String)>,
    Option<TempDir>,
)> {
    // Find shim library in installed locations
    let shim_path = match find_installed_shim() {
        Some(path) => path,
        None => {
            tracing::debug!("Command trace shim not found in installation, command tracing disabled");
            return Ok((None, Vec::new(), None));
        }
    };

    // Create temp directory for socket
    let temp_dir = TempDir::new()
        .context("Failed to create temp directory for command trace socket")?;
    let socket_path = temp_dir.path().join("cmdtrace.sock");

    // Create broadcast channel for events
    let (event_tx, _event_rx) = tokio::sync::broadcast::channel(1024);

    // Start CommandTraceBridge
    let config = CommandTraceBridgeConfig {
        socket_path: socket_path.clone(),
    };
    let bridge = CommandTraceBridge::new(config, event_tx).await?;

    // Get shim environment variables
    let shim_vars = shim_environment_vars(&socket_path, &shim_path);

    tracing::info!(
        socket_path = %socket_path.display(),
        shim_path = %shim_path.display(),
        "Command tracing enabled"
    );

    Ok((Some(bridge), shim_vars, Some(temp_dir)))
}

async fn spawn_command_trace_forwarder(
    bridge: &CommandTraceBridge,
    socket_path: String,
    session_id: String,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut event_rx = bridge.subscribe();  // Get a receiver from the bridge

    let handle = tokio::spawn(async move {
        let mut stream = match UnixStream::connect(&socket_path).await {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "Failed to connect to task manager socket");
                return;
            }
        };

        while let Ok(event) = event_rx.recv().await {
            // Convert SessionEvent to TaskManagerMessage::SessionEvent
            let message = TaskManagerMessage::SessionEvent {
                session_id: session_id.clone(),
                event: ah_rest_api_contract::types::SessionEvent::from(event),
            };

            // Serialize and send
            let payload = match serde_json::to_vec(&message) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to serialize command trace event");
                    continue;
                }
            };

            let len_bytes = (payload.len() as u32).to_le_bytes();
            if let Err(e) = stream.write_all(&len_bytes).await {
                tracing::error!(error = %e, "Failed to write event length");
                break;
            }
            if let Err(e) = stream.write_all(&payload).await {
                tracing::error!(error = %e, "Failed to write event payload");
                break;
            }
        }
    });

    Some(handle)
}

/// Find the command trace shim for development builds AND production installations.
///
/// This unified function works in all contexts:
/// - Development: cargo run from target/debug or target/release
/// - Testing: cargo test (Justfile pre-builds shim)
/// - Production: installed binaries with shim in standard locations
///
/// Search order:
/// 1. AH_COMMAND_TRACE_SHIM environment variable (explicit override)
/// 2. Development build detection (if exe in target/debug or target/release)
/// 3. Production installation (same dir as exe, then system lib paths)
///
/// Returns None if the shim is not found (graceful fallback, no build invocation).
fn find_installed_shim() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    const SHIM_NAME: &str = "libah_command_trace_shim.so";
    #[cfg(target_os = "macos")]
    const SHIM_NAME: &str = "libah_command_trace_shim.dylib";
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const SHIM_NAME: &str = "libah_command_trace_shim.so";

    // Prefix pattern for finding the shim in deps/ directory
    // Cargo may append hash like: libah_command_trace_shim-abc123.so
    #[cfg(target_os = "linux")]
    const SHIM_PREFIX: &str = "libah_command_trace_shim";
    #[cfg(target_os = "macos")]
    const SHIM_PREFIX: &str = "libah_command_trace_shim";
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const SHIM_PREFIX: &str = "libah_command_trace_shim";

    // 1. Check environment variable override (works in all contexts)
    if let Ok(path) = std::env::var("AH_COMMAND_TRACE_SHIM") {
        let shim_path = PathBuf::from(path);
        if shim_path.exists() {
            tracing::debug!(path = %shim_path.display(), "Found shim via AH_COMMAND_TRACE_SHIM");
            return Some(shim_path);
        }
        tracing::warn!(
            path = %shim_path.display(),
            "AH_COMMAND_TRACE_SHIM set but file not found"
        );
    }

    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!(error = %e, "Could not determine current executable path");
            return None;
        }
    };

    let exe_dir = match exe_path.parent() {
        Some(d) => d,
        None => {
            tracing::debug!("Could not determine executable directory");
            return None;
        }
    };

    // 2. Development build detection: check if exe is in target/debug or target/release
    let exe_dir_name = exe_dir.file_name().and_then(|n| n.to_str());
    let is_dev_build = matches!(exe_dir_name, Some("debug") | Some("release"));

    if is_dev_build {
        // In development, shim is in ./deps/ subdirectory
        let deps_dir = exe_dir.join("deps");
        if let Ok(entries) = std::fs::read_dir(&deps_dir) {
            // Find shim by prefix (handles cargo hash suffixes)
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with(SHIM_PREFIX) && path.is_file() {
                        tracing::debug!(
                            path = %path.display(),
                            "Found shim in development build deps/"
                        );
                        return Some(path);
                    }
                }
            }
        }
        tracing::debug!(
            deps_dir = %deps_dir.display(),
            "Development build detected but shim not found in deps/ - run 'cargo build -p ah-command-trace-shim'"
        );
    }

    // 3. Production installation: check alongside executable
    let shim_path = exe_dir.join(SHIM_NAME);
    if shim_path.exists() {
        tracing::debug!(path = %shim_path.display(), "Found shim alongside executable");
        return Some(shim_path);
    }

    // 4. Check standard system library paths (production only)
    #[cfg(target_os = "linux")]
    let lib_dirs = vec![
        PathBuf::from("/usr/lib"),
        PathBuf::from("/usr/local/lib"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu"),
    ];
    #[cfg(target_os = "macos")]
    let lib_dirs = vec![
        PathBuf::from("/usr/local/lib"),
        PathBuf::from("/opt/homebrew/lib"),
    ];
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let lib_dirs: Vec<PathBuf> = vec![];

    for dir in lib_dirs {
        let shim_path = dir.join(SHIM_NAME);
        if shim_path.exists() {
            tracing::debug!(path = %shim_path.display(), "Found shim in system library path");
            return Some(shim_path);
        }
    }

    tracing::debug!(
        exe_dir = %exe_dir.display(),
        "Command trace shim not found - command tracing will be disabled"
    );
    None
}
```

#### 3. Update TuiSessionConfig

**File**: `crates/ah-agents/src/tui_session.rs`

Add agent_env_vars field:

```rust
pub struct TuiSessionConfig {
    ...existing fields...
    pub agent_env_vars: Vec<(String, String)>,  // NEW
}

impl TuiSessionConfig {
    fn to_acp_session_config(&self) -> AcpSessionConfig {
        AcpSessionConfig {
            ...existing fields...
            agent_env_vars: self.agent_env_vars.clone(),  // NEW
        }
    }
}

pub struct TuiSessionConfigBuilder {
    ...existing fields...
    agent_env_vars: Option<Vec<(String, String)>>,  // NEW
}

impl TuiSessionConfigBuilder {
    pub fn agent_env_vars(mut self, vars: Vec<(String, String)>) -> Self {
        self.agent_env_vars = Some(vars);
        self
    }
}
```

## Shim Discovery: Unified Approach

### Decision Tree

```
find_installed_shim()
  │
  ├─ AH_COMMAND_TRACE_SHIM set?
  │  └─ YES → Check if file exists
  │     ├─ EXISTS → Return path ✓
  │     └─ NOT FOUND → Warn, continue search
  │
  ├─ Get current_exe() path
  │  └─ FAILED → Return None (graceful fallback)
  │
  ├─ Exe dir name == "debug" or "release"?
  │  └─ YES (Development Build)
  │     └─ Search ./deps/ for libah_command_trace_shim*.{so,dylib}
  │        ├─ FOUND → Return path ✓
  │        └─ NOT FOUND → Log hint about cargo build, continue
  │
  ├─ NO (Production or Test from deps/)
  │  ├─ Search same dir as exe for libah_command_trace_shim.{so,dylib}
  │  │  └─ FOUND → Return path ✓
  │  │
  │  └─ Search system lib paths (/usr/lib, /usr/local/lib, ...)
  │     └─ FOUND → Return path ✓
  │
  └─ Return None (command tracing disabled, log debug message)
```

### Unified `find_installed_shim()` Function

This single function works for development, testing, AND production:

**Locations searched (in order)**:

1. **`AH_COMMAND_TRACE_SHIM` env var** - explicit override (all contexts)
2. **Development build detection** - if exe in `target/debug/` or `target/release/`:
   - Search `./deps/` subdirectory (where cargo places cdylibs)
   - Example: `/path/to/project/target/debug/ah` → search `/path/to/project/target/debug/deps/`
3. **Production installation** - if exe NOT in target directory:
   - Search same directory as executable (shim installed alongside)
   - Search system library paths (`/usr/lib`, `/usr/local/lib`, `/opt/homebrew/lib`)
4. **Graceful fallback** - returns `None` if not found

**Never invokes build tools** - relies on pre-built shim from:

- Development: `cargo build` or `just build-rust`
- Tests: Justfile pre-builds via `CARGO_BUILD_AH_COMMAND_TRACE_SHIM`
- Production: Package installation includes shim

### Test Infrastructure (Separate)

**Crate**: `ah-command-trace-e2e-tests`
**Function**: `find_shim_path()`
**Use**: ONLY in test code that explicitly needs auto-build behavior
**Behavior**: Can auto-build with `cargo build -p ah-command-trace-shim`

This is separate from production code and only used in specialized test utilities.

### Justfile Integration

Already correct (line 47, 73):

```make
CARGO_BUILD_AH_COMMAND_TRACE_SHIM := "-p ah-command-trace-shim"
CARGO_BUILD_RUST_TEST_BINARIES := ... + CARGO_BUILD_AH_COMMAND_TRACE_SHIM + ...
```

Ensures shim is built before tests run.

## How `find_installed_shim()` Works in Each Context

### Development Build (cargo run)

```bash
# Run from project root
cargo run -p ah-cli -- agent start --agent acp ...
```

**Shim discovery**:

1. Exe path: `/path/to/project/target/debug/ah`
2. Exe dir: `/path/to/project/target/debug/` (dir name = "debug")
3. **Development mode detected** ✓
4. Search deps: `/path/to/project/target/debug/deps/libah_command_trace_shim*.so`
5. Find match (built by prior `cargo build` or Justfile)

**Requirement**: Shim must be pre-built via `cargo build -p ah-command-trace-shim` or `just build-rust`

### Test Suite (cargo test)

```bash
# Justfile ensures shim is built first
just test-rust
```

**Shim discovery**:

1. Test exe path: `/path/to/project/target/debug/deps/test_binary-abc123`
2. Exe dir: `/path/to/project/target/debug/deps/`
3. Search current dir (deps): `./libah_command_trace_shim*.so`
4. Find match (built by Justfile pre-build step)

**Requirement**: Justfile `CARGO_BUILD_AH_COMMAND_TRACE_SHIM` ensures pre-build

### Production Installation

```bash
# Installed via package manager or manual install
/usr/local/bin/ah agent start --agent acp ...
```

**Shim discovery**:

1. Exe path: `/usr/local/bin/ah`
2. Exe dir: `/usr/local/bin/` (dir name = "bin", NOT "debug" or "release")
3. **Production mode** (not development)
4. Search alongside exe: `/usr/local/bin/libah_command_trace_shim.so`
5. If not found, search system paths:
   - `/usr/lib/libah_command_trace_shim.so`
   - `/usr/local/lib/libah_command_trace_shim.so`
   - `/opt/homebrew/lib/libah_command_trace_shim.dylib` (macOS)

**Requirement**: Package installation must include shim in one of these locations

### Override (All Contexts)

```bash
# Explicit path override
export AH_COMMAND_TRACE_SHIM=/custom/path/to/shim.so
ah agent start --agent acp ...
```

**Shim discovery**:

1. Check env var: `AH_COMMAND_TRACE_SHIM=/custom/path/to/shim.so`
2. File exists? → Use it immediately
3. Skip all other search locations

## Testing

### Manual Testing with Demonstration Scenario

```bash
# Build the shim
cargo build -p ah-command-trace-shim

# Run the demonstration scenario
ah agent start \
  --agent acp \
  --acp-agent-cmd "mock-agent --scenario tests/scenarios/e2e/m4_command_tracing_demo.yaml" \
  --agent-ui-style ah \
  --task-manager-socket /tmp/test-task-manager.sock
```

Expected outcome:

- The ACP agent runs under the shim
- Commands executed by the scenario trigger shim events
- CommandTraceBridge converts them to SessionEvents
- Events flow to the task manager socket
- TUI displays fine-grained command execution details

### Automated Testing

Create integration test in `crates/ah-agents/tests/command_trace_integration.rs`:

```rust
#[tokio::test]
async fn test_command_trace_integration_with_acp_client() {
    // Setup task manager socket listener
    // Start ah tui acp-client with --task-manager-socket
    // Verify CommandStart/Chunk/End events are received
    // Verify ACP ToolUse/ToolResult events are also received
}
```

## Benefits

1. **Fine-Grained Visibility**: Captures every process execution, not just high-level tool calls
2. **Pipeline Transparency**: Sees individual processes in shell pipelines
3. **Interpreter Tracking**: Tracks subprocesses spawned by Python, Ruby, etc.
4. **Backward Compatible**: Only activates when `--task-manager-socket` is set
5. **Test Infrastructure Reuse**: Leverages M4 E2E test infrastructure in production
6. **Unified Event Stream**: CommandTrace events and ACP events flow through the same socket

## Risks and Mitigation

| Risk                           | Mitigation                                                            |
| ------------------------------ | --------------------------------------------------------------------- |
| Shim not available on platform | Graceful fallback: log warning and continue without command tracing   |
| Performance overhead from shim | Shim uses fail-open strategy; minimal overhead measured in E2E tests  |
| Socket path conflicts          | Use temp directories with unique names                                |
| Event ordering issues          | Both event sources use the same task manager socket, preserving order |
| Bridge lifecycle management    | Explicit shutdown in cleanup path                                     |

## Open Questions

1. Should command tracing be opt-in via CLI flag `--enable-command-tracing`?
   - **Decision**: Auto-enable when `--task-manager-socket` is set AND shim is found
2. Should we expose command tracing configuration to manual test scripts?
   - **Decision**: Yes, document in scenario playback guide
3. How to handle cross-platform differences (Linux LD_PRELOAD vs macOS DYLD_INSERT_LIBRARIES)?
   - **Decision**: `shim_environment_vars()` already handles this
4. How to find the shim in production deployments?
   - **Decision**: Never invoke build tools. Search installation paths (alongside `ah` binary, system lib dirs, env var override). Graceful fallback if not found.
5. Should test code use different shim discovery logic than production?
   - **Decision**: Yes. Tests use `ah-command-trace-e2e-tests::find_shim_path()` (can auto-build). Production uses `find_installed_shim()` (never builds).

## References

- [Command-Execution-Tracing.md](../specs/Public/Command-Execution-Tracing.md)
- [ACP.md](../specs/Public/ACP.md)
- [Agent-Activity-TUI-Integration-Tests.status.org](../specs/Public/Agent-Activity-TUI-Integration-Tests.status.org)
