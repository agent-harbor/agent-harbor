# Fleet E2E Test - Technical Design

This document describes the technical architecture of the E2E test infrastructure
for validating multi-OS fleet execution across the complete Agent Harbor stack.

## Table of Contents

- [Architecture Overview](#architecture-overview)
- [Test Philosophy](#test-philosophy)
- [Component Topology](#component-topology)
- [Test Orchestrator](#test-orchestrator)
- [Event Collection and Verification](#event-collection-and-verification)
- [Test Scenarios](#test-scenarios)
- [Execution Modes](#execution-modes)
- [Source File Organization](#source-file-organization)

## Architecture Overview

The fleet E2E test validates the complete multi-OS testing flow from REST API task
creation through leader execution and follower synchronization to aggregated results.

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│                         FLEET E2E TEST ARCHITECTURE                             │
│                                                                                 │
│  ┌───────────────────────────────────────────────────────────────────────────┐  │
│  │                      FleetTestOrchestrator                                 │  │
│  │  • Manages access point + executor lifecycle                               │  │
│  │  • Creates isolated test environment (ports, dirs, Mutagen)                │  │
│  │  • Coordinates test execution and cleanup                                  │  │
│  └─────────────────────────────┬─────────────────────────────────────────────┘  │
│                                │                                                │
│         ┌──────────────────────┼──────────────────────┐                         │
│         ▼                      ▼                      ▼                         │
│  ┌─────────────┐        ┌─────────────┐        ┌─────────────┐                  │
│  │ Access Point│        │ Executor 1  │        │ Executor 2  │                  │
│  │ (ah agent   │◀──────▶│ (ah agent   │        │ (ah agent   │                  │
│  │ access-pt)  │  QUIC  │  enroll)    │        │  enroll)    │                  │
│  │             │        │ Linux/Leader│        │ macOS/Follow│                  │
│  └──────┬──────┘        └──────┬──────┘        └──────┬──────┘                  │
│         │                      │                      │                         │
│         │ REST API             │ SSH-over-CONNECT     │ SSH-over-CONNECT        │
│         ▼                      │                      │                         │
│  ┌─────────────┐               │                      │                         │
│  │ Test Client │               └──────────┬───────────┘                         │
│  │ (REST +SSE) │                          │                                     │
│  └──────┬──────┘                          ▼                                     │
│         │                         ┌─────────────┐                               │
│         │                         │ Mutagen     │                               │
│         │                         │ Sync        │                               │
│         │                         │ (leader→    │                               │
│         │                         │  followers) │                               │
│         ▼                         └─────────────┘                               │
│  ┌──────────────────────────────────────────────────────────────────────────┐   │
│  │                    FleetEventCollector                                    │   │
│  │  • Subscribes to SSE stream                                               │   │
│  │  • Validates event ordering and completeness                              │   │
│  │  • Pattern-based assertions (FleetEventMatcher)                           │   │
│  └──────────────────────────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────────────────────────┘
```

### Design Goals

1. **End-to-End Validation**: Test the complete flow from REST API through execution
2. **Component Integration**: Verify all components work together (REST, QUIC, SSH, Mutagen)
3. **Event Fidelity**: Validate SSE events match expected fleet behavior
4. **Failure Resilience**: Test failure scenarios (partial failure, timeout, reconnection)
5. **Execution Mode Flexibility**: Support mock, container, and real VM execution

## Test Philosophy

### What We Test

These E2E tests validate the **integration of all fleet components**:

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│                         COMPONENTS UNDER TEST                                   │
│                                                                                 │
│  ┌─────────────────────────────────────────────────────────────────────────┐   │
│  │ REST API Layer                                                           │   │
│  │  • Task creation with fleet shape specification                          │   │
│  │  • Fleet availability checking                                           │   │
│  │  • Fleet assignment in response                                          │   │
│  │  • SSE event streaming                                                   │   │
│  └─────────────────────────────────────────────────────────────────────────┘   │
│                                                                                 │
│  ┌─────────────────────────────────────────────────────────────────────────┐   │
│  │ Control Plane                                                            │   │
│  │  • Access point QUIC listener                                            │   │
│  │  • Executor enrollment                                                   │   │
│  │  • HTTP CONNECT tunneling                                                │   │
│  │  • Connection health monitoring                                          │   │
│  └─────────────────────────────────────────────────────────────────────────┘   │
│                                                                                 │
│  ┌─────────────────────────────────────────────────────────────────────────┐   │
│  │ Execution Layer                                                          │   │
│  │  • Leader scenario execution                                             │   │
│  │  • Mutagen sync-fence before execution                                   │   │
│  │  • SSH command dispatch to followers                                     │   │
│  │  • Result aggregation                                                    │   │
│  └─────────────────────────────────────────────────────────────────────────┘   │
│                                                                                 │
│  ┌─────────────────────────────────────────────────────────────────────────┐   │
│  │ Event Pipeline                                                           │   │
│  │  • QUIC control events from leader to access point                       │   │
│  │  • SSE broadcast to REST clients                                         │   │
│  │  • Event ordering and completeness                                       │   │
│  └─────────────────────────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────────────────────────┘
```

### What We Mock

In **mock execution mode**, only the agent's LLM responses are mocked:

- **MockScenarioExecutor**: Returns deterministic commands from scenario files
- Executors still enroll and respond to SSH commands
- Mutagen sync still runs (local-to-local in mock mode)
- All events flow through the real event pipeline

### Difference from Unit/Integration Tests

| Test Type           | Scope                  | What's Real         | What's Mocked     |
| ------------------- | ---------------------- | ------------------- | ----------------- |
| Unit tests          | Single function/module | Function under test | Dependencies      |
| Integration tests   | Single crate           | Crate functionality | External services |
| **Fleet E2E tests** | **Complete stack**     | **All components**  | **Only LLM**      |

What "all components" covers depends on the execution mode, and each mode
supports only the claim in its row ([Execution Modes](#execution-modes)):

| Mode      | What a passing run shows                                                                         |
| --------- | ------------------------------------------------------------------------------------------------ |
| Mock      | Control plane, REST/SSE, orchestration and the event pipeline, with executors as local processes |
| Container | The above plus real `sshd`, Mutagen and networking between Linux hosts                           |
| VM        | The above across operating systems: the only mode whose result counts as multi-OS evidence       |

## Component Topology

### Access Point

The access point (`ah agent access-point`) provides:

- REST API server for task management
- SSE endpoint for event streaming
- QUIC listener for executor enrollment
- HTTP CONNECT proxy for SSH tunneling

```rust
pub struct AccessPointHandle {
    /// Process handle
    child: Child,
    /// REST API address
    rest_addr: SocketAddr,
    /// QUIC listener address for fleet services
    fleet_addr: SocketAddr,
    /// Unique test ID for isolation
    test_id: String,
}
```

### Executors

Executors (`ah agent enroll`) register with the access point:

```rust
pub struct ExecutorHandle {
    /// Process handle
    child: Child,
    /// Executor name
    name: String,
    /// Operating system
    os: OperatingSystem,
    /// Local SSH port (for SSH-over-CONNECT)
    ssh_port: u16,
    /// Workspace directory
    workspace: PathBuf,
}
```

### Test Client

The test client interacts with the REST API:

```rust
pub struct FleetTestClient {
    /// HTTP client for REST API
    http: reqwest::Client,
    /// Base URL for REST API
    base_url: Url,
    /// SSE event receiver
    events_rx: mpsc::Receiver<SessionEvent>,
}
```

## Test Orchestrator

### FleetTestOrchestrator

Manages the complete test lifecycle:

```rust
pub struct FleetTestOrchestrator {
    /// Test configuration
    config: FleetTestConfig,
    /// Access point handle
    access_point: Option<AccessPointHandle>,
    /// Enrolled executors
    executors: Vec<ExecutorHandle>,
    /// Mutagen project handle
    mutagen: Option<MutagenProjectHandle>,
    /// Temp directories for cleanup
    temp_dirs: Vec<TempDir>,
}

impl FleetTestOrchestrator {
    /// Create a new orchestrator with configuration
    pub fn new(config: FleetTestConfig) -> Self;

    /// Start the access point
    pub async fn start_access_point(&mut self) -> Result<&AccessPointHandle>;

    /// Enroll an executor
    pub async fn enroll_executor(&mut self, config: ExecutorConfig) -> Result<&ExecutorHandle>;

    /// Create a test client
    pub fn create_client(&self) -> Result<FleetTestClient>;

    /// Clean up all resources
    pub async fn cleanup(&mut self) -> Result<()>;
}
```

### FleetTestConfig

```rust
pub struct FleetTestConfig {
    /// Execution mode (mock, container, vm)
    pub mode: ExecutionMode,
    /// Number of executors per OS
    pub fleet_shape: FleetShape,
    /// Test timeout
    pub timeout: Duration,
    /// Whether to preserve temp dirs on failure
    pub preserve_on_failure: bool,
    /// Custom port allocations (None = auto)
    pub ports: PortConfig,
}
```

### Lifecycle Management

```
┌────────────────────────────────────────────────────────────────────────────────┐
│                         TEST LIFECYCLE                                          │
│                                                                                 │
│  1. Setup Phase                                                                 │
│     ┌─────────────┐     ┌─────────────┐     ┌─────────────┐                    │
│     │ Create temp │────▶│ Start access│────▶│ Enroll      │                    │
│     │ directories │     │ point       │     │ executors   │                    │
│     └─────────────┘     └─────────────┘     └─────────────┘                    │
│                                                    │                            │
│  2. Execution Phase                                ▼                            │
│     ┌─────────────┐     ┌─────────────┐     ┌─────────────┐                    │
│     │ Create task │────▶│ Execute     │────▶│ Collect     │                    │
│     │ via REST    │     │ scenario    │     │ SSE events  │                    │
│     └─────────────┘     └─────────────┘     └─────────────┘                    │
│                                                    │                            │
│  3. Verification Phase                             ▼                            │
│     ┌─────────────┐     ┌─────────────┐     ┌─────────────┐                    │
│     │ Validate    │────▶│ Assert      │────▶│ Verify      │                    │
│     │ events      │     │ results     │     │ file state  │                    │
│     └─────────────┘     └─────────────┘     └─────────────┘                    │
│                                                    │                            │
│  4. Cleanup Phase                                  ▼                            │
│     ┌─────────────┐     ┌─────────────┐     ┌─────────────┐                    │
│     │ Stop        │────▶│ Terminate   │────▶│ Remove      │                    │
│     │ Mutagen     │     │ processes   │     │ temp dirs   │                    │
│     └─────────────┘     └─────────────┘     └─────────────┘                    │
│                                                                                 │
└────────────────────────────────────────────────────────────────────────────────┘
```

## Event Collection and Verification

### FleetEventCollector

Subscribes to SSE and collects events:

```rust
pub struct FleetEventCollector {
    /// Collected events
    events: Vec<CollectedEvent>,
    /// SSE connection
    sse_stream: EventSource,
    /// Collection timeout
    timeout: Duration,
}

pub struct CollectedEvent {
    /// Event type
    event_type: String,
    /// Event payload
    payload: serde_json::Value,
    /// Reception timestamp
    received_at: DateTime<Utc>,
}

impl FleetEventCollector {
    /// Collect events until condition is met or timeout
    pub async fn collect_until<F>(&mut self, predicate: F) -> Result<Vec<CollectedEvent>>
    where
        F: Fn(&CollectedEvent) -> bool;

    /// Collect events until session completes
    pub async fn collect_until_complete(&mut self) -> Result<Vec<CollectedEvent>>;
}
```

### FleetEventMatcher

Pattern-based event assertions:

```rust
pub struct FleetEventMatcher {
    patterns: Vec<EventPattern>,
}

pub enum EventPattern {
    /// Expect specific event type
    Type(String),
    /// Expect event with field value
    Field { event_type: String, field: String, value: serde_json::Value },
    /// Expect event sequence
    Sequence(Vec<EventPattern>),
    /// Expect one of multiple patterns
    OneOf(Vec<EventPattern>),
    /// Expect event for each host
    ForEachHost { hosts: Vec<String>, pattern: Box<EventPattern> },
}

impl FleetEventMatcher {
    /// Verify events match all patterns
    pub fn verify(&self, events: &[CollectedEvent]) -> Result<MatchResult>;

    /// Assert events match patterns, panic with detailed diff on failure
    pub fn assert_matches(&self, events: &[CollectedEvent]);
}
```

### Event Ordering Rules

The test verifies strict ordering of fleet events:

```
fenceStarted(snapshotId)
    │
    ▼
fenceResult(hosts: {host1: consistent, host2: consistent, ...})
    │
    ├──▶ hostStarted(host1) ──▶ hostLog*(host1) ──▶ hostExited(host1, code)
    │
    ├──▶ hostStarted(host2) ──▶ hostLog*(host2) ──▶ hostExited(host2, code)
    │
    └──▶ hostStarted(host3) ──▶ hostLog*(host3) ──▶ hostExited(host3, code)
            │
            ▼ (all hostExited received)
        summary(passed: [...], failed: [...], unknown: [...])
```

## Test Scenarios

### Scenario Definition

Test scenarios define expected behavior:

```yaml
# tests/fleet-e2e/scenarios/happy-path.yaml
name: happy-path
description: All hosts execute successfully
fleet:
  shape:
    linux: { min: 1, max: 1 }
    macos: { min: 1, max: 1 }
leader_commands:
  - type: create_file
    path: test.txt
    content: 'hello world'
  - type: sync_fence
  - type: followers_run
    command: 'cat test.txt'
    selector: all
expected_events:
  - type: fenceStarted
  - type: fenceResult
    hosts_status: all_consistent
  - type: hostStarted
    count: 2 # leader + 1 follower
  - type: hostExited
    count: 2
    all_zero: true
  - type: summary
    passed_count: 2
    failed_count: 0
expected_output:
  all_hosts_contain: 'hello world'
```

### Scenario Types

| Scenario          | Description              | Key Assertions                                                                                                                                        |
| ----------------- | ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `happy-path`      | All hosts succeed        | All exit codes 0, summary shows all passed                                                                                                            |
| `partial-failure` | One host fails           | Non-zero aggregate, failed list contains host                                                                                                         |
| `sync-timeout`    | Fence takes too long     | Timeout error, no host events                                                                                                                         |
| `host-disconnect` | Host disconnects mid-run | `hostExited` outcome `unknown`, summary lists it under `unknown`, non-zero aggregate ([Failure Modes](../../specs/Multi-OS-Testing.md#failure-modes)) |
| `selector-filter` | Tag-based selection      | Only matching hosts receive commands                                                                                                                  |

## Execution Modes

### Mock Mode (Default)

Uses mock executors that respond to SSH commands locally:

```
┌──────────────┐     ┌──────────────┐     ┌──────────────┐
│ Mock Executor│     │ Mock Executor│     │ Mock Executor│
│ (local proc) │     │ (local proc) │     │ (local proc) │
│              │     │              │     │              │
│ Responds to  │     │ Responds to  │     │ Responds to  │
│ SSH locally  │     │ SSH locally  │     │ SSH locally  │
└──────────────┘     └──────────────┘     └──────────────┘
```

- Fast execution (no containers/VMs)
- No real network latency
- Suitable for CI/quick iteration
- Enable with: default or `AH_FLEET_E2E_MODE=mock`

### Container Mode

Uses Docker containers as executors:

```
┌──────────────┐     ┌──────────────┐     ┌──────────────┐
│ Docker       │     │ Docker       │     │ Docker       │
│ Container    │     │ Container    │     │ Container    │
│ (Linux)      │     │ (Linux)      │     │ (Linux)      │
│              │     │              │     │              │
│ Real sshd    │     │ Real sshd    │     │ Real sshd    │
│ Real Mutagen │     │ Real Mutagen │     │ Real Mutagen │
└──────────────┘     └──────────────┘     └──────────────┘
```

- More realistic execution
- Tests real SSH and Mutagen
- Requires Docker
- Enable with: `AH_FLEET_E2E_MODE=container` and `AH_CONTAINER_TESTS=1`

### VM Mode

Uses real VMs as executors:

```
┌──────────────┐     ┌──────────────┐     ┌──────────────┐
│ Linux VM     │     │ macOS VM     │     │ Windows VM   │
│ (QEMU/Incus) │     │ (QEMU)       │     │ (QEMU)       │
│              │     │              │     │              │
│ Real OS      │     │ Real OS      │     │ Real OS      │
│ Real network │     │ Real network │     │ Real network │
└──────────────┘     └──────────────┘     └──────────────┘
```

- Full fidelity testing
- Tests actual cross-OS behavior
- Requires VM infrastructure
- Enable with: `AH_FLEET_E2E_MODE=vm` and `AH_FLEET_VM_E2E_TESTS=1`

## Source File Organization

```
tests/fleet-e2e/
├── DESIGN.md                      # This document
├── Cargo.toml                     # Crate definition
│
├── src/
│   ├── lib.rs                     # Crate root, re-exports
│   │
│   ├── # Test Orchestration
│   ├── orchestrator.rs            # FleetTestOrchestrator
│   ├── config.rs                  # FleetTestConfig, ExecutorConfig
│   ├── handles.rs                 # AccessPointHandle, ExecutorHandle
│   │
│   ├── # Event Collection
│   ├── event_collector.rs         # FleetEventCollector
│   ├── event_matcher.rs           # FleetEventMatcher, EventPattern
│   │
│   ├── # Test Client
│   ├── client.rs                  # FleetTestClient (REST + SSE)
│   │
│   ├── # Execution Modes
│   ├── modes/
│   │   ├── mod.rs
│   │   ├── mock.rs                # MockExecutorBackend
│   │   ├── container.rs           # ContainerExecutorBackend
│   │   └── vm.rs                  # VmExecutorBackend
│   │
│   ├── # Utilities
│   ├── port_allocator.rs          # Dynamic port allocation
│   ├── temp_dirs.rs               # Temp directory management
│   └── assertions.rs              # Common test assertions
│
├── scenarios/
│   ├── happy-path.yaml
│   ├── partial-failure.yaml
│   ├── sync-timeout.yaml
│   ├── host-disconnect.yaml
│   └── selector-filter.yaml
│
└── tests/
    ├── # Core Scenarios
    ├── happy_path.rs              # Basic success scenario
    ├── partial_failure.rs         # One host fails
    ├── sync_timeout.rs            # Fence timeout handling
    ├── selector_filter.rs         # Tag-based selection
    │
    ├── # Advanced Scenarios
    ├── reconnection.rs            # Host disconnect/reconnect
    ├── large_sync.rs              # Large file sync performance
    ├── concurrent_tasks.rs        # Multiple tasks in parallel
    │
    └── # Mode-Specific
        ├── container_tests.rs     # Container-mode tests (gated)
        └── vm_tests.rs            # VM-mode tests (gated)
```

## Test Gating

Tests are gated by environment variables to control execution:

| Variable                      | Effect                             |
| ----------------------------- | ---------------------------------- |
| `AH_FLEET_E2E_TESTS=1`        | Enable fleet E2E tests (mock mode) |
| `AH_FLEET_E2E_MODE=mock`      | Use mock executors (default)       |
| `AH_FLEET_E2E_MODE=container` | Use Docker containers              |
| `AH_FLEET_E2E_MODE=vm`        | Use real VMs                       |
| `AH_CONTAINER_TESTS=1`        | Enable container tests             |
| `AH_FLEET_VM_E2E_TESTS=1`     | Enable VM tests                    |

Example usage:

```bash
# Run mock-mode tests
AH_FLEET_E2E_TESTS=1 just test-rust-single happy_path

# Run container-mode tests
AH_FLEET_E2E_TESTS=1 AH_FLEET_E2E_MODE=container AH_CONTAINER_TESTS=1 \
  just test-rust-single container_tests

# Run VM-mode tests
AH_FLEET_E2E_TESTS=1 AH_FLEET_E2E_MODE=vm AH_FLEET_VM_E2E_TESTS=1 \
  just test-rust-single vm_tests
```

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
