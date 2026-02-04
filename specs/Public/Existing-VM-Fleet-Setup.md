# Existing VM Fleet Setup — Architecture

## Summary

This document describes the architecture for setting up **existing VMs** (or bare-metal machines) as fleet workers for multi-OS testing. It complements the [VM-Recipes](VM-Recipes-for-Multi-OS-Testing.md) approach (which creates VMs from scratch via Nix/QEMU) by providing tooling that works with any SSH-accessible machine regardless of how it was provisioned.

The design addresses four orthogonal concerns:

1. **SSH Remote Execution** — a reusable abstraction for running commands on remote hosts.
2. **VM Provisioning Recipe** — idempotent setup of any VM as a fleet worker.
3. **Source Sync + Remote Build** — transferring a working copy to VMs and building from source.
4. **Fleet Orchestrator** — end-to-end coordination of setup, sync, build, and test across a fleet.

Milestones tracking implementation progress are in [Multi-OS-Testing.status.md](Multi-OS-Testing.status.md) (M5A–M5H).

## Context and Motivation

The [Multi-OS Testing](Multi-OS-Testing.md) spec defines a leader/follower model where executors enrolled via `ah agent enroll` (see [Executor Enrollment](Executor-Enrollment.md)) run commands across Linux, macOS, and Windows. The [VM-Recipes](VM-Recipes-for-Multi-OS-Testing.md) spec covers creating VMs from scratch, but this requires lengthy build times (30–90 minutes per OS) and QEMU/KVM infrastructure.

In practice, developers and CI environments often have **pre-existing VMs** — cloud instances, on-premises machines, or local VMs managed by third-party hypervisors (Parallels, VMware, UTM, Hyper-V). These machines need a standardized recipe to become fleet workers, and the development workflow requires a fast iteration loop: sync code, build, test, fix, repeat.

## Crate Dependency Graph

```
ah-fleet-orchestrator (M5F–M5G)
  ├── ah-vm-provision   (M5B–M5C)
  ├── ah-source-sync    (M5D–M5E)
  └── ah-remote-exec    (M5A)
        └── ah-domain-types, ah-config-types
```

All crates follow the library-first pattern established by `ah-followerd`, `ah-access-pointd`, and `ah-fleetctl`: the library exposes all logic, and a thin CLI binary delegates to it.

---

## 1. SSH Remote Execution Layer (`ah-remote-exec`)

### Purpose

Provide a reusable Rust library for executing commands on remote hosts over SSH, abstracting authentication, connection multiplexing, retry logic, and per-OS command dispatch.

### Prior Art

The SSH execution logic in `ah-harness-vm::VMInstance::exec()` (`crates/ah-harness-vm/src/lib.rs`) already implements retry-on-transient-error, timeout handling, and `sshpass` support for password-based auth. This crate extracts and generalizes that logic so it works with any SSH-accessible host (not just QEMU VMs managed by the harness).

The `SshBridge` trait in `ah-ssh-bridge` operates at the QUIC/CONNECT transport layer. `ah-remote-exec` operates at a higher level, wrapping actual OpenSSH commands for imperative remote execution. The two are complementary.

### Key Types

```rust
/// Authentication method for SSH connections.
pub enum AuthMethod {
    /// SSH key file (identity file path).
    KeyFile(PathBuf),
    /// Password via sshpass (for legacy VMs or initial provisioning).
    Password(String),
    /// SSH agent forwarding (uses SSH_AUTH_SOCK).
    Agent,
}

/// Configuration for a remote host.
pub struct RemoteHost {
    /// Hostname or IP address.
    pub host: String,
    /// SSH port (default: 22).
    pub port: u16,
    /// Username for SSH connections.
    pub username: String,
    /// Authentication method.
    pub auth: AuthMethod,
    /// Operating system (affects command dispatch).
    pub os: OperatingSystem,
    /// Optional tags for selector matching.
    pub tags: Vec<Tag>,
}

/// Output of a remote command execution.
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration: Duration,
}

/// Trait for remote command execution, enabling mock implementations in tests.
pub trait RemoteExecutor: Send + Sync {
    fn exec(&self, command: &str, timeout: Duration) -> Result<ExecOutput>;
    fn copy_to(&self, local: &Path, remote: &str) -> Result<()>;
    fn copy_from(&self, remote: &str, local: &Path) -> Result<()>;
    fn is_reachable(&self, timeout: Duration) -> Result<bool>;
}
```

### SSH ControlMaster

Following the [Multi-OS Testing](Multi-OS-Testing.md) spec (Session Start Preflight), `ah-remote-exec` manages persistent SSH connections via OpenSSH ControlMaster:

- `start_control_master()` — opens a master connection to the remote host, placing the socket in a session-scoped temporary directory.
- Subsequent `exec()` calls reuse the master connection via `-o ControlPath=...`, eliminating per-command handshake overhead.
- `stop_control_master()` — sends `-O exit` to the master, removing the socket file.

### Per-OS Command Dispatch

Commands are wrapped according to the target OS, matching the [per-host command adapters](Multi-OS-Testing.md) contract:

| OS      | Shell                                  | Working Dir                               | Example                                                                    |
| ------- | -------------------------------------- | ----------------------------------------- | -------------------------------------------------------------------------- |
| Linux   | `bash -lc '...'`                       | `/workspaces/proj` or configured          | `ssh host -- bash -lc 'cd /workspaces/proj && make'`                       |
| macOS   | `zsh -lc '...'`                        | `/Volumes/ah-overlays/proj` or configured | `ssh host -- zsh -lc 'cd /path && make'`                                   |
| Windows | `powershell -NoProfile -Command "..."` | `S:\` or configured                       | `ssh host powershell -NoProfile -Command "Set-Location S:\\; cargo build"` |

### Transient Error Handling

Transient SSH errors (connection refused, reset, timeout, broken pipe, `kex_exchange_identification`) trigger automatic retry with exponential backoff, up to a configurable maximum attempt count. This logic is extracted from `ah-harness-vm::VMInstance::is_transient_ssh_error()`.

### Configuration

Config types are added to `ah-config-types` and participate in the standard config-core precedence chain (CLI > env `AH_*` > repo config):

```toml
[[remote-hosts]]
name = "linux-vm"
host = "192.168.64.10"
port = 22
username = "agent"
auth = "key"
key-file = "~/.ssh/id_ed25519"
os = "linux"
tags = ["arch=x86_64", "role=ci"]

[[remote-hosts]]
name = "macos-vm"
host = "192.168.64.11"
port = 22
username = "admin"
auth = "password"
os = "darwin"
tags = ["arch=aarch64"]
```

---

## 2. VM Provisioning Recipe (`ah-vm-provision`)

### Purpose

Idempotent provisioning of any SSH-accessible machine as a fleet worker, installing all prerequisites for multi-OS testing.

### Design Principles

- **Idempotent**: Every step checks whether its effect is already present before executing. Running the recipe twice produces the same result.
- **Modular**: Steps are individually re-runnable. A failed step can be retried without re-executing earlier steps.
- **Observable**: Each step emits structured JSON progress events for harness consumption.
- **Verify mode**: A read-only verification pass checks all steps are satisfied without modifying the VM.

### Provisioning Steps

Steps execute in order. Each step uses `ah-remote-exec` to SSH into the target VM.

#### Step 1: OS Detection

- Runs `uname -s` (Linux/macOS) or checks for PowerShell (Windows).
- Sets OS-specific flags for subsequent steps.
- Idempotency: always runs (pure read).

#### Step 2: Nix Installation (`NixInstallStep`)

- **Precondition check**: `nix --version` succeeds → skip.
- **Linux/macOS**: Downloads and runs the official Nix installer in multi-user daemon mode:
  ```bash
  curl -L https://nixos.org/nix/install | sh -s -- --daemon
  ```
- **Windows**: Deferred (Windows Nix support is experimental; uses native toolchains instead).
- **Verification**: `nix --version` and `nix-env --version` return expected output.

#### Step 3: Build Prerequisites (`BuildPrerequisitesStep`)

- **With Nix** (Linux/macOS): `nix profile install nixpkgs#git nixpkgs#curl nixpkgs#rsync`
- **Without Nix** (Windows): `winget install Git.Git` or checks existing installation.
- **Precondition check**: Each tool's `--version` succeeds → skip that tool.

#### Step 4: SSH Key Setup (`SshKeySetupStep`)

- Copies the fleet SSH public key to `~/.ssh/authorized_keys` on the remote VM.
- Ensures correct permissions (700 for `.ssh/`, 600 for `authorized_keys`).
- **Precondition check**: Key already present in `authorized_keys` → skip.

#### Step 5: Workspace Setup (`WorkspaceSetupStep`)

- Creates standard workspace directories:
  - Linux: `~/workspace`
  - macOS: `~/workspace`
  - Windows: `C:\workspace`
- **Precondition check**: Directory exists → skip.

#### Step 6: Follower Install (`FollowerInstallStep`)

Two modes:

- **Nix mode**: `nix profile install` from the project flake (reproducible, uses Nix cache).
- **Binary copy mode**: `scp` the pre-built `ah-followerd` binary to the VM (fast iteration, no Nix required on target).

**Precondition check**: `ah-followerd --version` returns expected version → skip.

#### Step 7: Fleet Enrollment (`FleetEnrollStep`)

- Runs `ah-followerd --fleet <name> --name <vm-name> --os <os> --tag <tags>` on the remote VM.
- Captures the enrollment record (JSON) and stores it locally.
- **Precondition check**: Enrollment record for this host already exists → skip.

### CLI

```bash
# Provision a VM (all steps)
ah-vm-provision setup --host linux-vm --config fleet.toml

# Verify a VM is properly provisioned (read-only)
ah-vm-provision verify --host linux-vm --config fleet.toml

# Run a specific step only
ah-vm-provision setup --host linux-vm --step nix-install
```

---

## 3. Source Sync + Remote Build (`ah-source-sync`)

### Purpose

Synchronize the current working copy (or a specific git ref) to remote VMs and execute builds, enabling a fast development iteration loop.

### Source Sync

#### rsync Mode (Default)

Uses rsync over SSH to transfer the working directory to the remote VM:

```bash
rsync -az --delete \
  --filter=':- .gitignore' \
  --exclude='target/' --exclude='node_modules/' --exclude='.git/' \
  -e "ssh -p <port> -i <key> -o ControlPath=<socket>" \
  ./ <user>@<host>:<workspace>/
```

Key flags:

- `--filter=':- .gitignore'` — respects `.gitignore` patterns, avoiding transfer of build artifacts and dependencies.
- `--delete` — ensures the remote workspace is an exact mirror of local state (critical for reproducible builds).
- Additional excludes configurable via TOML config and CLI flags.
- ControlMaster socket reuse for SSH transport (from `ah-remote-exec`).

#### git-ref Mode (CI)

For CI workflows where a clean checkout is preferred:

1. Push the current branch/tag to a remote accessible by the VM.
2. SSH to the VM and run `git clone` or `git fetch + checkout`.

This mode is useful when the local working directory has uncommitted changes that should not be included.

### Why rsync, Not Mutagen?

The [Multi-OS Testing](Multi-OS-Testing.md) spec (M6/M8) defines Mutagen for **continuous bi-directional sync** during coding sessions. rsync here serves a different purpose: **one-shot source transfer** before a build. The distinction:

| Aspect    | rsync (M5D)                                 | Mutagen (M6/M8)                        |
| --------- | ------------------------------------------- | -------------------------------------- |
| Direction | One-way (local → remote)                    | Bi-directional                         |
| Trigger   | Explicit CLI invocation                     | Continuous daemon                      |
| Use case  | Development iteration (sync + build + test) | Live coding session sync               |
| State     | Stateless                                   | Session-based with conflict resolution |

Both are needed; they serve complementary workflows.

### Remote Build

After syncing, `ah-source-sync` can execute a build on the remote VM:

#### Build Profiles

| OS      | Default Build Command               | Rationale                                                                 |
| ------- | ----------------------------------- | ------------------------------------------------------------------------- |
| Linux   | `nix develop --command cargo build` | Reuses the project's Nix dev shell for exact env match                    |
| macOS   | `nix develop --command cargo build` | Same Nix dev shell, Darwin-specific packages resolved by flake            |
| Windows | `cargo build`                       | Nix dev shell not available on Windows; uses pre-installed Rust toolchain |

Build profiles are configurable per-host via TOML config, allowing overrides for specific VMs (e.g., a Windows VM with a custom MSVC toolchain path).

#### Build Output

- stdout/stderr streamed to a unique log file per build (following test writing guidelines).
- Exit code returned for aggregation by the orchestrator.
- Build artifacts remain on the remote VM for subsequent test runs (incremental builds).

### CLI

```bash
# Sync working directory to a VM
ah-source-sync sync --host linux-vm --config fleet.toml

# Sync and build
ah-source-sync build --host linux-vm --config fleet.toml

# Sync a specific git ref
ah-source-sync sync --host linux-vm --git-ref feature-branch

# Dry-run (report what would be synced)
ah-source-sync sync --host linux-vm --dry-run
```

---

## 4. Fleet Orchestrator (`ah-fleet-orchestrator`)

### Purpose

End-to-end coordination of provisioning, syncing, building, and testing across a fleet of VMs. Composes the three lower-level crates into a single workflow.

### Orchestration Flow

```
  ┌──────────────────────────────────────────────────────┐
  │                 ah-fleet-orchestrator                 │
  │                                                      │
  │  1. Connect to all VMs (parallel SSH reachability)   │
  │  2. Provision if --provision (parallel per-VM)       │
  │  3. Sync working copy (parallel rsync per-VM)        │
  │  4. Build on all VMs (parallel per-VM)               │
  │  5. Run tests on selected VMs (parallel per-VM)      │
  │  6. Aggregate results + collect logs                 │
  └──────────────────────────────────────────────────────┘
```

Each stage runs in parallel across VMs with a configurable concurrency limit. A failure in one VM does not block others; per-VM results are collected independently.

### Configuration

The orchestrator uses a TOML configuration file defining the fleet:

```toml
[fleet]
name = "dev-fleet"
default-workspace = "~/workspace/agent-harbor"

[[fleet.hosts]]
name = "linux-vm"
host = "192.168.64.10"
port = 22
username = "agent"
auth = "key"
key-file = "~/.ssh/id_ed25519"
os = "linux"
tags = ["arch=x86_64"]
workspace = "~/workspace/agent-harbor"

[[fleet.hosts]]
name = "macos-vm"
host = "192.168.64.11"
port = 22
username = "admin"
auth = "password"
os = "darwin"
tags = ["arch=aarch64"]

[[fleet.hosts]]
name = "windows-vm"
host = "192.168.64.12"
port = 22
username = "admin"
auth = "password"
os = "windows"
tags = ["arch=x86_64"]

[sync]
excludes = ["target/", "node_modules/", ".git/", "result/"]
respect-gitignore = true

[build]
default-command = "cargo build"
# Per-OS overrides
[build.linux]
command = "nix develop --command cargo build"
[build.darwin]
command = "nix develop --command cargo build"
[build.windows]
command = "cargo build"
```

### Result Aggregation

The orchestrator collects per-VM results into a `FleetResult`:

```rust
pub struct FleetResult {
    /// Per-host results.
    pub hosts: Vec<HostResult>,
    /// Aggregate exit code: 0 if all succeed, non-zero if any fails.
    pub aggregate_exit_code: i32,
    /// Total wall-clock duration.
    pub total_duration: Duration,
}

pub struct HostResult {
    pub hostname: String,
    pub os: OperatingSystem,
    pub exit_code: i32,
    pub stdout_log: PathBuf,
    pub stderr_log: PathBuf,
    pub duration: Duration,
}
```

Results are presented as a summary table on the terminal and as JSON for harness consumption.

### Selector Support

The orchestrator reuses `ah-domain-types::TargetSelector` for host/tag/all filtering, consistent with the [followers run](Multi-OS-Testing.md) contract:

```bash
# Run tests on all VMs
ah-fleet-orchestrator test --all -- cargo test

# Run tests only on Linux VMs
ah-fleet-orchestrator test --tag os=linux -- cargo test

# Run tests on a specific VM
ah-fleet-orchestrator test --host macos-vm -- cargo test
```

### CLI Subcommands

| Subcommand | Action                                                           |
| ---------- | ---------------------------------------------------------------- |
| `setup`    | Provision VMs (run provisioning recipe)                          |
| `sync`     | Sync working copy to VMs (rsync)                                 |
| `build`    | Sync + build on VMs                                              |
| `test`     | Sync + build + run tests on VMs                                  |
| `full`     | Provision + sync + build + test (full workflow)                  |
| `verify`   | Check all VMs are reachable and properly provisioned (read-only) |

---

## Security Considerations

- SSH keys for fleet access should be dedicated per-fleet, not reused from personal keys.
- Password-based auth (via `sshpass`) is supported for initial provisioning but should be replaced with key-based auth as part of the setup recipe.
- The `--delete` flag in rsync removes files on the remote that don't exist locally. This is intentional for reproducible builds but means the remote workspace should be dedicated to fleet testing.
- Fleet configuration files containing passwords should not be committed to version control. Use environment variables or external secret stores for sensitive credentials.

## References

- [Multi-OS Testing](Multi-OS-Testing.md) — leader/follower model, sync fence, run-everywhere contract
- [Executor Enrollment](Executor-Enrollment.md) — QUIC control plane, SPIFFE identity
- [VM-Recipes](VM-Recipes-for-Multi-OS-Testing.md) — creating VMs from scratch via Nix/QEMU
- [Persistent SSH Connections](../Research/How-to-persistent-SSH-connections.md) — ControlMaster/ControlPersist patterns
- [Configuration](Configuration.md) — config-core precedence chain
