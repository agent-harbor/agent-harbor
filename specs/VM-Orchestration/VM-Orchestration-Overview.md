# VM Orchestration — Overview and Abstractions

This folder tracks first-class integrations with VM orchestration tools that can provision and manage virtual machines for sandboxed agent execution, as referenced by the Session Starting Points and Sandboxing specifications.

## Rust Traits: Low-Level VM API (AH-agnostic) and AH Adapter

We split responsibilities into two layers:

- Low-level AH-agnostic trait: a toolbox of generic VM primitives that any VM orchestration tool can implement.
- High-level AH adapter: translates Agent Harbor concepts (starting points, sandboxed execution, workspace provisioning) into calls to the low-level API. This lives in an AH crate and is not part of the low-level trait.

### Low-Level Trait (AH-agnostic)

```rust
use std::path::{Path, PathBuf};
use std::collections::HashMap;

/// Opaque identifiers; implementations may encode native IDs internally.
pub type VmId = String;

#[derive(Clone, Debug)]
pub struct VmInfo {
    pub id: VmId,
    pub name: String,
    pub state: VmState,
    pub arch: Option<String>,      // e.g., "x86_64", "aarch64"
    pub os: Option<String>,        // e.g., "linux", "windows"
    pub ssh_endpoint: Option<SshEndpoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Paused,
    Error,
}

#[derive(Clone, Debug)]
pub struct SshEndpoint {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct VmCreateOptions<'a> {
    pub name: Option<&'a str>,
    pub image: &'a str,            // image name, path, or URL
    pub cpus: Option<u32>,
    pub memory_mb: Option<u32>,
    pub disk_gb: Option<u32>,
    pub mounts: Vec<VmMount<'a>>,
    pub cloud_init: Option<&'a Path>,
}

#[derive(Clone, Debug)]
pub struct VmMount<'a> {
    pub host_path: &'a Path,
    pub guest_path: &'a str,
    pub writable: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ExecOptions<'a> {
    pub cwd: Option<&'a str>,
    pub env: HashMap<&'a str, &'a str>,
    pub user: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub struct ExecResult {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(thiserror::Error, Debug)]
pub enum VmError {
    #[error("orchestrator not available: {0}")] NotAvailable(&'static str),
    #[error("VM not found: {0}")] NotFound(String),
    #[error("VM already exists: {0}")] AlreadyExists(String),
    #[error("operation failed: {0}")] OperationFailed(String),
    #[error("SSH connection failed: {0}")] SshFailed(String),
    #[error("timeout")] Timeout,
    #[error("io error: {0}")] Io(#[from] std::io::Error),
    #[error("other: {0}")] Other(String),
}

pub trait VmOrchestrator: Send + Sync {
    /// Implementation identifier (e.g., "lima", "qemu", "hyperv", "virtualbox").
    fn id(&self) -> &'static str;

    /// Human-readable name for display.
    fn name(&self) -> &'static str;

    /// Platforms this orchestrator supports.
    fn supported_platforms(&self) -> &'static [&'static str]; // e.g., ["macos"], ["linux"], ["windows"]

    /// Check whether the implementation is available and usable on this system.
    fn is_available(&self) -> bool;

    /// List available/supported images for this orchestrator.
    fn list_images(&self) -> Result<Vec<String>, VmError>;

    /// Create a new VM from an image. Returns its VmId.
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError>;

    /// Start a stopped VM.
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError>;

    /// Stop a running VM.
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError>;

    /// Delete a VM and its associated resources.
    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError>;

    /// Get VM information.
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError>;

    /// List all VMs managed by this orchestrator.
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError>;

    /// Execute a command inside the VM. Returns when command completes.
    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError>;

    /// Copy file(s) from host to VM.
    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError>;

    /// Copy file(s) from VM to host.
    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError>;

    /// Get SSH endpoint for direct SSH access (if available).
    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError>;

    /// Take a snapshot of the VM (if supported).
    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let _ = (vm, name);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Restore VM to a snapshot (if supported).
    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        let _ = (vm, snapshot);
        Err(VmError::NotAvailable(self.id()))
    }

    /// List snapshots for a VM (if supported).
    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let _ = vm;
        Err(VmError::NotAvailable(self.id()))
    }
}
```

### Design Choices and Rationale

- **AH-agnostic surface**: No starting points, task IDs, or AH concepts leak into the trait. Callers work with generic VMs, images, and commands.
- **Common denominators**: The methods reflect capabilities present across Lima/QEMU/VirtualBox/Hyper-V, enabling portable automation.
- **Optional snapshots**: Some backends have robust snapshot support (VirtualBox, Hyper-V, QEMU with qcow2). Others may not. Making these optional preserves portability.
- **SSH as common interface**: Most VM orchestrators provide SSH access; this gives a reliable exec path when native exec isn't available.
- **Sync Result API**: Keeps CLI/TUI code straightforward. Implementations internally enforce timeouts and non-blocking behavior.
- **`exec` is a low-level utility, not the agent-execution path**: The sync `fn exec(...) -> Result<ExecResult>` buffers `stdout`/`stderr` in full and returns only on completion, which is fine for short provisioning/health commands (`ah health --self-check`, one-shot setup) but insufficient for a long-running agent session — no incremental streaming, no mid-run control, unbounded buffers. Agent sessions MUST NOT be driven through `exec`; they run over the enrollment-channel `ExecutorControl` path (`LaunchSession` / `DispatchProcess`) defined in [Executor-Enrollment.md](../Executor-Enrollment.md), which streams output, supports cancellation, and carries the `ExecutionPrincipalContext`. A future revision MAY add an async `GuestSession` handle (`fn open_session(&self, vm: &VmId) -> Result<GuestSession>` yielding a streaming, cancellable process handle) as the low-level counterpart, but even then agent orchestration stays on the `ExecutorControl` path; `exec` remains the buffered convenience call.

### High-Level AH Adapter (in `ah-vm` crate)

An AH-specific adapter provides:

- Standard AH VM configurations (filesystem snapshots enabled, agent tooling pre-installed).
- Integration with `SandboxExecutor` trait for starting point management.
- Image fetching, verification, and caching via `ah vm images fetch`.
- Discovery/reuse of existing VMs by name pattern.

This separation keeps the low-level trait reusable outside Agent Harbor and allows us to iterate on AH VM configurations without changing backend implementations.

## The gosti substrate (`GostiOrchestrator`)

<!-- cspell:words gosti GOSTI NDJSON -->

Agent Harbor's VM substrate converges on **gosti** — the `vm-harness` VM
backend library (Nim, Apache-2.0, `metacraft-labs/gosti`) — as the _single_
implementation of the hypervisor backends (incus, libvirt/QEMU, tart, UTM,
Hyper-V, WSL, Lima, …). Agent Harbor does not link gosti's code and does not
copy any of it: `crates/ah-vm/src/backends/gosti.rs` is a **thin binding**
(`GostiOrchestrator`) that implements the `VmOrchestrator` trait above by
driving gosti's generic-CRUD façade and parsing its frozen `--json` envelope.
gosti has no knowledge of Agent Harbor; everything AH-specific (provisioning
steps, sandbox/session launch, fleet enrollment) stays on the AH side. The
campaign plan is `reprobuild-specs: Sovereign-CI-Fleet-And-GOSTI-Substrate`
(milestones GOSTI2 and AH1); the wire contract is gosti `docs/design.md` §8.1
(envelope, verbs, exit codes) and §8.6 (cross-invocation state).

### Transports

The binding speaks the **same argv** over two transports, and parses the same
envelope from each:

| Transport  | How a verb runs                                                                        | Where the envelope is                                                                     |
| ---------- | -------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| **local**  | spawns `vm-harness crud <verb> [<name>] [flags…] [-- <guest argv>]` as a child process | the child's stdout (exactly one line); the process exit code is the frozen code           |
| **remote** | `POST /v1/exec` to a `vm-harness serve` daemon, `argv = ["crud", "<verb>", …]`         | the **last** `log` event of the NDJSON stream; the terminal `exit` event carries the code |

Remote requests authenticate with `Authorization: Bearer <token>`. The token is
an operator/controller credential for the daemon host: the binding never logs
it and redacts it from `Debug` output.

### Verb and error mapping

Every `VmOrchestrator` method maps one-to-one onto a crud verb (`create_vm`,
`start_vm`, `stop_vm`, `delete_vm`, `get_vm`, `list_vms`, `exec`, `copy_to_vm`,
`copy_from_vm`, `ssh_endpoint`, `snapshot`, `restore_snapshot`,
`list_snapshots`). The VM **name** is the identity: `VmId` is the logical
name, and the binding generates one when `VmCreateOptions::name` is `None`.

The binding branches on the frozen exit code, never on message text:

| Exit / transport outcome                                       | `VmError`                                          |
| -------------------------------------------------------------- | -------------------------------------------------- |
| 0 with an `ok: true` envelope                                  | success                                            |
| 2 `bad-args`, 5 `backend-error`                                | `OperationFailed(message)`                         |
| 3 `not-found`                                                  | `NotFound(message)`                                |
| 4 `backend-unavailable`                                        | `NotAvailable("gosti")`                            |
| 1 `internal`, anything unforeseen                              | `Other(message)`                                   |
| local: `vm-harness` binary missing                             | `NotAvailable("gosti")`                            |
| remote: endpoint unreachable (DNS / connection refused)        | `NotAvailable("gosti")` — nothing ran              |
| remote: HTTP 401/403                                           | `OperationFailed` ("credentials rejected")         |
| remote: HTTP 503 (`handlers_saturated`) after bounded retries  | `NotAvailable("gosti")`                            |
| remote: an `error` event, or the stream ends without an `exit` | `StateUnknown` — reconcile via `list_vms`/`get_vm` |

`StateUnknown` is deliberate: once a request has reached the daemon, a broken
stream does not tell the caller whether the verb ran, so a reconciler must not
take a destructive action on it (see the `StateUnknown` doc on `VmError`).

### Inputs that differ between transports

- **Cloud-init user-data.** Local: forwarded as `--user-data <path>` (gosti
  reads the file). Remote: the binding reads the file on the _caller's_ host
  and sends its bytes in the request's `userData` field; the daemon
  materializes them and appends `--user-data` itself. Either way gosti's
  backend-aware guard answers `backend-unavailable` (→ `NotAvailable`) on a
  backend that cannot seed cloud-init — never a silent boot without it.
- **`copy_to_vm` / `copy_from_vm`.** Local only. Over serve a host path would
  resolve on the _daemon_ host, not the caller's, so the remote binding fails
  closed (`OperationFailed`) until serve grows a file-transfer route.
- **Mounts** (`VmCreateOptions::mounts`) and **`list_images`** fail closed on
  both transports: gosti has no backend that attaches shares and no image
  listing verb yet.
- **State directory.** `--state-dir` selects gosti's crud store (§8.6). Over
  serve it names a path on the daemon host.

### Concurrency

gosti holds a per-VM lock for each verb and answers `backend-error` ("busy")
when it cannot take it within its lock timeout. The binding therefore
**serializes calls per VM name** within a process (shared by every clone of one
`GostiOrchestrator`), so concurrent AH callers queue in-process instead of
failing on gosti's lock.

### Configuration and selection

| Variable                   | Meaning                                                                                |
| -------------------------- | -------------------------------------------------------------------------------------- |
| `AH_VM_HARNESS_BIN`        | local transport: the `vm-harness` binary (default: `vm-harness` on `PATH`)             |
| `AH_VM_HARNESS_BACKEND`    | gosti backend id forwarded as `--backend` (default: gosti's own resolution)            |
| `AH_VM_HARNESS_STATE_DIR`  | gosti crud store root forwarded as `--state-dir`                                       |
| `AH_VM_HARNESS_REMOTE`     | selects the remote transport: `host:port` (plain HTTP) or an `http(s)://host:port` URL |
| `AH_VM_HARNESS_TOKEN`      | remote bearer token                                                                    |
| `AH_VM_HARNESS_TOKEN_FILE` | file holding the remote bearer token (preferred over the variable; whitespace trimmed) |

gosti is **opt-in**: `ah vm --orchestrator gosti`, `AH_VM_ORCHESTRATOR=gosti`
(the `ah vm` default), or `AH_SANDBOX_VM_ORCHESTRATOR=gosti` (the daemon's
sandbox VM launcher). The native Rust backends remain the defaults until the
parity conditions below hold.

### Retiring the native backends

The native `qemu_kvm`/`lima`/`hyperv`/`tart`/`utm`/`wsl` backends are
duplicated backend code and are removed once gosti covers what their callers
use. The removal (GOSTI2 PR-6) and the default flip are gated on:

1. host-to-guest **mounts** in at least the backends the sandbox launcher uses;
2. cloud-init user-data on **incus** (today only libvirt seeds NoCloud);
3. an image-listing verb for `ah vm gc`/`images`;
4. a real-hypervisor run of `t_ah_creates_vm_via_gosti` on incus (Linux) and
   tart (macOS) on non-production hosts.

### Correctness gate: `t_ah_creates_vm_via_gosti`

`crates/ah-vm/tests/t_ah_creates_vm_via_gosti.rs` drives create → start → exec
→ copy → snapshot → stop → delete through `GostiOrchestrator` against the
**real, Nix-pinned gosti binary** running its deterministic, file-backed `mock`
backend (the `vm-harness-fixture` shipped in gosti's package), with each verb a
separate process, over **both** transports (the serve case spawns a local
`vm-harness serve` on loopback). It covers failure injection
(`VMH_MOCK_FAIL`, `VMH_MOCK_UNAVAILABLE`), wrong-token rejection, unreachable
endpoints, and interoperability with a VM created by the fixture script
itself. No hypervisor, no network beyond loopback. It is not a mock of
gosti: the only stand-in is gosti's own sanctioned mock _backend_, below the
CLI, serve, and wire contract that the binding is responsible for. The flake
input `vm-harness` pins the gosti revision, the dev shell puts `vm-harness` and
`vm-harness-fixture` on `PATH`, and `just test-gosti-binding` runs the gate
(and the stub-based contract test) on the required Linux and macOS CI legs; a
missing fixture fails the gate when `AH_REQUIRE_GOSTI_FIXTURE=1` rather than
skipping.

## Candidate Orchestrators

### Tier 1: Primary targets (committed)

| Orchestrator | Host    | Guests supported              | Notes                                                                                                                                                                                                                                                                                                                                                                       |
| ------------ | ------- | ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Tart         | macOS   | macOS, Linux (ARM64)          | Apple Silicon only. Wraps Apple Virtualization.framework. OCI image distribution; upstream golden images at `ghcr.io/cirruslabs/`. CLI-first; installable via `brew install cirruslabs/cli/tart` _or_ `pkgs.tart` from nixpkgs (the Nix derivation preserves VZ entitlements correctly). AH itself shells out to whichever `tart` is on PATH. See [Tart](https://tart.run). |
| Lima         | macOS   | Linux (primary), macOS (v2.1) | Native macOS experience, good Linux VM support, cloud-init, rosetta for x86 emulation. For Linux guests on Mac hosts; macOS-guest mode in v2.1 is experimental and Tart is preferred for macOS guests today.                                                                                                                                                                |
| QEMU/KVM     | Linux   | Linux, Windows, macOS         | Direct hardware virtualization, best performance on Linux. Backs the user's `~/dotfiles/windows-vm.nix` via libvirt; backs the NixThePlanet/Apple-Vision OCR pattern for macOS-on-Linux-host CI.                                                                                                                                                                            |
| Hyper-V      | Windows | Windows, Linux                | Native Windows hypervisor, good performance.                                                                                                                                                                                                                                                                                                                                |

### Tier 2: Secondary targets (planned)

| Orchestrator | Platforms | Notes                                              |
| ------------ | --------- | -------------------------------------------------- |
| VirtualBox   | All       | Cross-platform, widely available, snapshot support |
| Multipass    | All       | Ubuntu-focused, simple CLI, cloud-init support     |
| Parallels    | macOS     | Commercial, excellent performance, good API        |

### Tier 3: Future candidates (not committed)

| Orchestrator              | Platforms             | Notes                                            |
| ------------------------- | --------------------- | ------------------------------------------------ |
| VMware Fusion/Workstation | macOS, Windows, Linux | Commercial, needs API investigation              |
| WSL2                      | Windows               | Not strictly a VM but provides Linux environment |
| Vagrant                   | All                   | Orchestration layer over multiple providers      |
| Firecracker               | Linux                 | MicroVMs, very fast boot, limited features       |
| Cloud Hypervisor          | Linux                 | Modern VMM, good for lightweight VMs             |

## VM Provisioning

**Key insight**: VMs just need standard Agent Harbor installation. Use any distro
the user prefers, run the standard install script, and verify with `ah health --self-check`.
No special "agent environment" modules or pre-built images are required.

### Provisioning Methods

#### 1. Remote Provisioning via `ah`

The `ah` binary can install Agent Harbor on any machine given SSH or WinRM access:

```bash
# Install AH on a remote machine and enroll it as an executor
ah executor provision --host user@192.168.1.50 --enroll --access-point https://ah.example.com

# Install AH with ZFS setup for optimal snapshot performance
ah executor provision --host user@192.168.1.50 --setup-zfs --enroll

# Just install AH without enrollment (for standalone use)
ah executor provision --host user@192.168.1.50
```

This command:

- Detects the remote OS (Linux distro, macOS, Windows)
- Connects via SSH (all platforms) or WinRM (Windows)
- Installs Agent Harbor via the appropriate method
- Optionally configures ZFS/Btrfs for filesystem snapshots
- Optionally enrolls the machine as an executor with an access point
- Verifies installation with `ah health --self-check`

See [Executor-Enrollment.md](../Executor-Enrollment.md) and [Multi-OS-Testing.md](../VM-Recipes-for-Multi-OS-Testing.md)
for details on executor enrollment and fleet management.

#### 2. Manual Installation

1. Create a VM with any Linux distribution (Alpine, Ubuntu, Fedora, NixOS, etc.)
2. Run the standard AH install script: `curl -fsSL https://agent-harbor.dev/install.sh | sh`
3. Optionally configure ZFS/Btrfs for filesystem snapshots
4. Verify with `ah health --self-check`

#### 3. Pre-built ZFS-enabled Images (Optional)

For users who want ZFS-based snapshots without manual setup, we publish pre-built
images created with Packer:

- **GHCR** for OCI-compatible images
- **Direct downloads** with SHA256SUMS for QCOW2/VHD/VMDK formats

Image variants:

- `agent-harbor-alpine-zfs-{arch}` - Alpine + ZFS + AH installed
- `agent-harbor-ubuntu-zfs-{arch}` - Ubuntu LTS + ZFS + AH installed

These images provide:

- ZFS already configured with a pool for workspace snapshots
- Agent Harbor pre-installed and verified
- SSH hardened (key-only auth)
- Ready for immediate use or executor enrollment

Build infrastructure uses Packer with templates for each orchestrator format.
Images are rebuilt on each AH release.

Every Agent Harbor guest image now ships its OS's snapshot provider: Btrfs
(default) or ZFS at `/home/agent` on Linux, AgentHarborFS over WinFsp on
Windows, and AgentHarborFS over FSKit on macOS
([Cloud-VM-Base-Images.md § 3.2](../Cloud-VM-Base-Images.md#32-snapshot-provider-in-vm-guest-images)).
The ZFS images listed here are the Linux ZFS variant of that requirement; the
pool is `ahpool`.

<!-- Added by G6 v5 N6 (D12, D13); approved by Zahary Karadjov, 2026-11-21. -->

## Directory Structure

```
specs/VM-Orchestration/
├── VM-Orchestration-Overview.md      # This file
├── VM-Description-Template.md        # Template for new orchestrator docs
├── Lima.md                           # Lima-specific details
├── QEMU-KVM.md                       # QEMU/KVM-specific details
├── Hyper-V.md                        # Hyper-V-specific details
├── VirtualBox.md                     # VirtualBox-specific details
└── ...
```

## References

- [Session-Starting-Points.md](../Session-Starting-Points.md) - Starting point management spec
- [Session-Starting-Points.plan.org](../../milestones/Session-Starting-Points.plan.org) - Implementation status and milestones
- [Sandboxing-Strategies.md](../Sandboxing/Agent-Harbor-Sandboxing-Strategies.md) - Sandboxing overview
- [Multi-OS-Testing.md](../Multi-OS-Testing.md) - Leader/followers fleet execution
- [Executor-Enrollment.md](../Executor-Enrollment.md) - Executor enrollment protocol
