# Fleet Orchestrator Guide

This guide explains how to use the `ah-fleet-orchestrator` CLI for managing multi-OS VM fleets in Agent Harbor.

## Overview

The fleet orchestrator coordinates operations across multiple VMs with different operating systems (Linux, macOS, Windows). It provides:

- **Parallel execution**: Run operations on all VMs simultaneously
- **Configurable concurrency**: Limit concurrent VM operations
- **Stage-based workflow**: Connect, Provision, Sync, Build stages
- **Failure isolation**: A failure on one VM doesn't block others
- **Structured output**: JSON events for harness consumption

## Installation

The orchestrator is built as part of the Agent Harbor workspace:

```bash
# Build the orchestrator
cargo build --release -p ah-fleet-orchestrator

# Or run directly
cargo run --release -p ah-fleet-orchestrator -- --help
```

## Quick Start

### 1. Create a Configuration File

Create a `fleet.toml` file:

```toml
[fleet]
name = "my-fleet"
concurrency = 3
connect-timeout-secs = 30

[[vms]]
name = "linux-vm"
hostname = "192.168.8.75"
username = "zahary"
os = "linux"
workspace = "~/workspace"

[[vms]]
name = "macos-vm"
hostname = "10.211.55.5"
username = "zahary"
os = "macos"
workspace = "~/workspace"
```

### 2. Verify Connectivity

Check that all VMs are reachable:

```bash
ah-fleet-orchestrator verify --config fleet.toml
```

### 3. Run Orchestration

Execute a full orchestration flow:

```bash
ah-fleet-orchestrator full --config fleet.toml
```

## CLI Commands

### verify

Verify SSH connectivity to all VMs in the fleet.

```bash
ah-fleet-orchestrator verify --config fleet.toml
```

This runs only the Connect stage to check if all VMs are reachable.

### setup

Provision VMs with required tools and configurations.

```bash
ah-fleet-orchestrator setup --config fleet.toml
```

Runs: Connect + Provision stages.

The provisioning stage is idempotent - running it multiple times is safe.

### sync

Start or flush Mutagen file synchronization.

```bash
ah-fleet-orchestrator sync --config fleet.toml
```

Runs: Connect + Sync stages.

### build

Build the project on all VMs.

```bash
ah-fleet-orchestrator build --config fleet.toml
```

Runs: Connect + Sync + Build stages.

### full

Run all orchestration stages.

```bash
ah-fleet-orchestrator full --config fleet.toml
```

Runs: Connect + Provision + Sync + Build stages.

### test

Execute tests on selected VMs and collect results.

```bash
# Run on all VMs
ah-fleet-orchestrator test --config fleet.toml --all -- cargo test

# Run on specific hosts
ah-fleet-orchestrator test --config fleet.toml --host linux-vm --host macos-vm -- cargo test

# Run on VMs with a specific tag
ah-fleet-orchestrator test --config fleet.toml --tag build -- cargo test

# With timeout and results directory
ah-fleet-orchestrator test --config fleet.toml --all --timeout 600 --results-dir ./test-results -- cargo test
```

## Global Options

| Option                | Description                                        |
| --------------------- | -------------------------------------------------- |
| `-c, --config <PATH>` | Path to configuration file (default: `fleet.toml`) |
| `--concurrency <N>`   | Override concurrency limit (0 = unlimited)         |
| `--json`              | Output results as JSON                             |
| `-v, --verbose`       | Increase verbosity (-v, -vv, -vvv)                 |

## Configuration Reference

### Fleet Settings

```toml
[fleet]
# Fleet name for identification and logging (required)
name = "production-fleet"

# Maximum concurrent VM operations (0 = unlimited, default: 0)
concurrency = 3

# SSH connection timeout in seconds (default: 30)
connect-timeout-secs = 30

# Provisioning timeout per VM in seconds (default: 600)
provision-timeout-secs = 600

# Sync timeout in seconds (default: 120)
sync-timeout-secs = 120

# Build timeout per VM in seconds (default: 600)
build-timeout-secs = 600

# SSH public key for provisioning (optional)
ssh-public-key = "ssh-ed25519 AAAA..."
```

### VM Configuration

```toml
[[vms]]
# Unique name for this VM (required)
name = "linux-vm"

# SSH hostname or IP address (required)
hostname = "192.168.8.75"

# SSH username (required)
username = "zahary"

# SSH port (default: 22)
port = 22

# Operating system: "linux", "macos", "darwin", or "windows" (required)
os = "linux"

# Remote workspace path (required)
workspace = "~/workspace"

# Tags for filtering and selection (optional)
tags = ["primary", "build"]

# Authentication method (optional, defaults to SSH agent)
# Options: agent, key-file, password
auth = { type = "agent" }
# auth = { type = "key-file", path = "~/.ssh/id_ed25519" }
# auth = { type = "password", password = "secret" }
```

Prefer `agent` or `key-file`. A `password` written in the configuration file is readable by
anyone who can read that file; see
[Existing-VM-Fleet-Setup.md § Security Considerations](../specs/Existing-VM-Fleet-Setup.md#security-considerations).

### Build Overrides

Override build settings for specific VMs:

```toml
[[vms]]
name = "windows-vm"
hostname = "10.211.55.4"
username = "zahary"
os = "windows"
workspace = "C:\\workspace"

[vms.build-overrides]
# Override build command for this VM
build-command = "cargo build --target x86_64-pc-windows-msvc"

# Override test command
test-command = "cargo test --target x86_64-pc-windows-msvc"

# Additional environment variables
env = { RUSTFLAGS = "-C target-cpu=native" }
```

### Build Settings

Global build settings:

```toml
[build]
# Project name for build logs
project-name = "agent-harbor"

# Directory for build logs
log-dir = "./build-logs"

# Global environment variables
env = { CARGO_INCREMENTAL = "1" }

# Skip Mutagen flush before build
skip-flush = false
```

### Sync Settings

Mutagen synchronization settings:

```toml
[sync]
# Local path to sync from
local-path = "."

# Sync mode (two-way-safe, two-way-resolved, one-way-replica)
sync-mode = "two-way-resolved"

# Additional ignore patterns
extra-ignores = ["target/", "node_modules/", ".git/", ".env", "fleet.toml"]
```

Everything under `local-path` that no ignore pattern excludes is copied to every VM, and
in the two-way modes a VM's edits are copied back. Keep the fleet configuration, `.env`
files and any other credential outside the synchronized tree, or list them in
`extra-ignores`. Use `one-way-replica` when the VMs should not write to your checkout.

## Orchestration Stages

| Stage         | Description                                       |
| ------------- | ------------------------------------------------- |
| **Connect**   | SSH reachability check with timeout               |
| **Provision** | Install Nix, tools, create workspace (idempotent) |
| **Sync**      | Start/flush Mutagen file synchronization          |
| **Build**     | Execute build command on VM                       |

### Stage Dependencies

- **setup**: Connect -> Provision
- **sync**: Connect -> Sync
- **build**: Connect -> Sync -> Build
- **full**: Connect -> Provision -> Sync -> Build
- **verify**: Connect only

## Output Formats

### Human-Readable (Default)

```
=== Orchestration Summary ===
Fleet: my-fleet
Stages: [Connect, Provision, Sync, Build]
Duration: 45.32s

Results:
  [+] linux-vm (Linux) - Success in 15.20s
  [+] macos-vm (MacOS) - Success in 18.45s
  [x] windows-vm (Windows) - Failed in 11.67s
      Error: Build failed: exit code 1

Total: 2 succeeded, 1 failed
```

### JSON Output

```bash
ah-fleet-orchestrator full --config fleet.toml --json
```

```json
{
  "fleet_name": "my-fleet",
  "stages_executed": ["Connect", "Provision", "Sync", "Build"],
  "success": false,
  "success_count": 2,
  "failure_count": 1,
  "total_duration_secs": 45.32,
  "vm_results": [
    {
      "vm_name": "linux-vm",
      "os": "Linux",
      "status": "Success",
      "total_duration_secs": 15.2
    },
    {
      "vm_name": "macos-vm",
      "os": "MacOS",
      "status": "Success",
      "total_duration_secs": 18.45
    },
    {
      "vm_name": "windows-vm",
      "os": "Windows",
      "status": "Failed",
      "error": "Build failed: exit code 1",
      "total_duration_secs": 11.67
    }
  ]
}
```

## Examples

### Cross-Platform Testing

Run tests on all platforms:

```bash
ah-fleet-orchestrator test --config fleet-cross-platform.toml --all \
  --results-dir ./test-results \
  -- cargo test --release
```

### Linux-Only Deployment

Target only Linux VMs:

```bash
ah-fleet-orchestrator test --config fleet.toml --tag linux \
  -- cargo build --release
```

### Parallel Provisioning

Provision all VMs simultaneously:

```bash
ah-fleet-orchestrator setup --config fleet.toml --concurrency 0
```

### Sequential Build

Build one VM at a time (useful for debugging):

```bash
ah-fleet-orchestrator build --config fleet.toml --concurrency 1 -vv
```

### CI/CD Integration

```yaml
# GitHub Actions example
- name: Run Fleet Tests
  run: |
    ah-fleet-orchestrator test \
      --config fleet.toml \
      --all \
      --json \
      --results-dir ./results \
      -- cargo test --release
  env:
    SSH_AUTH_SOCK: ${{ secrets.SSH_AUTH_SOCK }}
```

## Programmatic Usage

The orchestrator can also be used as a library:

```rust
use ah_fleet_orchestrator::{FleetConfig, FleetOrchestrator, TestSelector};
use std::path::Path;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Load configuration
    let config = FleetConfig::from_file(Path::new("fleet.toml"))?;

    // Create orchestrator
    let orchestrator = FleetOrchestrator::new(config);

    // Verify connectivity
    let verify_result = orchestrator.execute_verify().await?;
    println!("Verified {} VMs", verify_result.success_count);

    // Run tests
    let test_result = orchestrator.run_tests(
        TestSelector::all(),
        "cargo test",
        Duration::from_secs(300),
        Some("./results".into()),
    ).await?;

    if !test_result.is_success() {
        return Err("tests failed on at least one VM".into());
    }
    println!("All tests passed!");
    Ok(())
}
```

## Troubleshooting

### Connection Timeouts

**Problem**: VMs fail the Connect stage with timeout errors.

**Solutions**:

1. Increase timeout: `connect-timeout-secs = 60`
2. Check network connectivity: `ping vm-hostname`
3. Verify SSH service is running on VM
4. Test SSH manually: `ssh user@hostname`

### Provisioning Failures

**Problem**: Provision stage fails on some VMs.

**Solutions**:

1. Run with verbose logging: `-vvv`
2. Check VM has internet access for Nix downloads
3. Verify sudo access on VM
4. Check disk space: `df -h`

### Build Failures

**Problem**: Build succeeds locally but fails on VM.

**Solutions**:

1. Check build logs in the results directory
2. Verify workspace is synced: `ah-fleet-orchestrator sync`
3. Check VM has required build tools
4. Use build overrides for platform-specific commands

### Windows-Specific Issues

**Problem**: Windows VM fails with "command not found".

**Solutions**:

1. Use PowerShell syntax in commands
2. Use full paths for executables
3. Set up WSL2 for Unix-like environments
4. Use build overrides for Windows-specific commands

## See Also

- [VM Setup Guide](vm-setup-guide.md) - How to prepare VMs for fleet testing
- Example configurations in `examples/`
- E2E tests in `tests/fleet-vm-e2e/`
