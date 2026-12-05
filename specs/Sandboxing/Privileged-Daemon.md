# Privileged Daemon (`ah-fs-snapshots-daemon`)

<!-- cspell:words PEERGROUPS -->

## Purpose

The privileged daemon is a long‑lived `root` process that performs operations requiring elevated privileges on behalf of unprivileged CLI callers. It exists so that users do not need `sudo` for every sandbox invocation or snapshot operation.

The daemon serves two categories of functionality:

1. **Filesystem snapshot management** — ZFS, Btrfs, and AgentHarborFS mount operations that require root for device/mount manipulation.
2. **Sandbox launch** (macOS) — chroot, privilege drop, and Seatbelt application for sandboxed workloads.

On Linux, sandbox setup uses user namespaces (no daemon involvement needed for namespace/cgroup/seccomp setup). The daemon's role on Linux is limited to snapshot and mount operations.

---

## Startup and lifecycle

### How the daemon starts

The daemon is started via `scripts/start-ah-fs-snapshots-daemon.sh`:

1. Build release binaries (`ah-fs-snapshots-daemon`, `daemonctl`, `agentharborfs-fuse-host`).
2. Compute a worktree‑isolated socket path (via `daemonctl`) to prevent conflicts across multiple checkouts.
3. Create the socket directory with `chmod 700`.
4. Clear previous log files.
5. Launch the daemon with `sudo -b` (backgrounded, non‑interactive), inheriting select environment variables (`RUST_LOG`, binary paths for FUSE/interpose helpers).
6. Poll readiness with `daemonctl ping` (up to 30 seconds).

### Privilege requirements

The daemon must run as `root` (checked via `geteuid() == 0`). When not running as root, filesystem operations are prefixed with `sudo -n` (non‑interactive; fails immediately if a password is required).

### Modes of operation

- **Socket mode** (default): Listens on a Unix domain socket for client requests.
- **Stdin mode**: Reads requests from stdin (used for testing and debugging).
- **macOS subcommands**: `install` / `uninstall` / `status` for LaunchDaemon system service management.

### Graceful shutdown

1. Stop accepting new connections.
2. Wait up to **30 seconds** for active sessions to complete.
3. Send `SIGKILL` to remaining session processes.
4. Clean up chroot directories (best‑effort, async).
5. Remove the socket file.

---

## IPC: Unix domain socket

### Socket location

- **Development**: Worktree‑isolated path under `/tmp/agent-harbor/` including a workspace identifier hash.
- **Production**: `/tmp/agent-harbor/ah-fs-snapshots-daemon`.

### Socket permissions

The socket file is currently set to `0o666` (world‑readable/writable) after binding. The socket directory is created with `0o700`.

> **Security note**: In production, socket permissions should be restricted via group‑based access control (e.g., an `agentharborfs` group with `0o770`). The current `0o666` is acceptable for single‑user development but must be tightened for multi‑user deployments.

### Client authentication

Access to the daemon is gated by Unix file permissions on the socket: any process that can open the socket can send requests. The daemon does not authenticate clients beyond that, but it reads each connection's peer credentials once, when it accepts the connection — `SO_PEERCRED` plus the supplementary groups from `SO_PEERGROUPS` on Linux, `getpeereid(2)` on macOS — and uses them to authorise every request that names an identity (below) and as the owner of the results it creates for the caller.

Future hardening option: restrict the socket to a specific group.

### Requested identities are authorised against the peer

A request that names a uid and gid makes the daemon act as that identity: it chowns files and directories to it, or spawns a process that runs as it. Because the daemon runs as root, the identity must never be chosen by the caller beyond what the caller already is. Every such request is authorised by **one** function (`authorize_requested_identity` in `crates/ah-fs-snapshots-daemon/src/server.rs`) against the peer credentials of the connection that sent it:

- A **root peer** (peer uid 0) may name any identity. Root could already act as any user directly, so this grants nothing.
- **Any other peer** may name only its own uid, and only a gid it holds: its primary gid, or one of its supplementary groups where the platform reports them to the daemon (Linux, `SO_PEERGROUPS`). On macOS only the primary gid is available, so a non-root peer there may name only its primary gid. Naming uid 0, another user's uid, or a group the peer does not hold is refused.
- A peer whose credentials **could not be read** may name only the daemon's own effective uid, and only a gid the daemon process itself holds, so an unverifiable peer never obtains an identity change relative to the daemon.

The check runs in the request dispatcher, before the handler is called, so a refused request creates no runtime directory, mount point or tmpfs, chowns nothing and spawns nothing. The refusal is returned as an `Error` response naming the request, the peer uid and the requested identity.

The rule applies to these requests, which are every `Request` variant whose payload carries a uid or gid:

| Request                                | Identity fields            | What the daemon does as that identity                                                                                       |
| -------------------------------------- | -------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `LaunchAgentHarborFsSandbox`           | `uid`, `gid`               | Executes the sandboxed child after `setgid`/`setuid` (macOS).                                                               |
| `RegisterDecisionToken`                | `run_as_uid`, `run_as_gid` | Binds a single-use elevation capability to the identity.                                                                    |
| `MountAgentHarborFsFuse`               | `uid`, `gid`               | Chowns the runtime directory, tmpfs backstore and mount point, and runs the FUSE host (privileges dropped to the identity). |
| `MountAgentHarborFsInterpose`          | `uid`, `gid`               | Chowns the runtime directory and runs `agentharborfs-daemon` as the identity.                                               |
| `MountAgentHarborFsInterposeWithHints` | `uid`, `gid`               | As `MountAgentHarborFsInterpose`.                                                                                           |

`RunElevated` also carries `run_as_uid`/`run_as_gid`. It is authorised by its single-use decision token, which must bind exactly that identity; the token's registration is the request that passes the rule above, so `RunElevated` cannot reach an identity its registrant could not name. The other requests carry no caller-chosen identity: the owned ZFS requests (`CreateZfsOwned`, `SnapshotZfsOwned`, `CloneZfsOwned`, …) carry a `ZfsResourceIdentity` of ownership labels, not a uid or gid, and the requests that chown a result back to the caller (`CreateZfsOwned`, `CloneBtrfs`, `SnapshotBtrfs`) use the peer credentials themselves.

This is the rule the daemon has always stated for sandbox launches. Before 2026-12-01 it was applied only to `LaunchAgentHarborFsSandbox` and (uid only) `RegisterDecisionToken`; the FUSE and interpose mounts used the requested identity unchecked, so a peer able to open the socket could have the root daemon run a FUSE host as root or an interpose daemon as another user (`issues/2026-12-01-the-snapshot-daemon-runs-fuse-and-interpose-hosts-as-whatever-uid-the-request-names.org`).

Clients therefore name an identity they hold. A non-root AgentHarborFS client names its effective uid, and the workspace directory's group when it holds that group (as its effective gid, or on Linux as a supplementary group), otherwise its effective gid. A root client names the workspace directory's owner, as before. The macOS sandbox launch and the FUSE helpers name the caller's effective uid and gid.

---

## Wire protocol

### Encoding

Requests and responses are SSZ‑encoded (Ethereum Serialization), then hex‑encoded, one message per line:

```
client → server:  hex_encode(ssz_encode(Request)) \n
server → client:  hex_encode(ssz_encode(Response)) \n
```

File descriptors (for PTY forwarding) are passed out‑of‑band via `SCM_RIGHTS` ancillary data on the Unix socket.

### Request types

| Request                                | Description                                    | Platform    |
| -------------------------------------- | ---------------------------------------------- | ----------- |
| `Ping`                                 | Health check / readiness probe                 | All         |
| `ListZfsSnapshots`                     | List snapshots for a ZFS dataset               | Linux/macOS |
| `SnapshotZfs`                          | Create a ZFS snapshot                          | Linux/macOS |
| `CloneZfs`                             | Clone a ZFS snapshot to a new dataset          | Linux/macOS |
| `DeleteZfs`                            | Recursively delete a ZFS dataset               | Linux/macOS |
| `SetMountpointZfs`                     | Set mountpoint property and mount              | Linux/macOS |
| `UnmountZfs`                           | Unmount a ZFS dataset                          | Linux/macOS |
| `CloneBtrfs`                           | Clone a Btrfs subvolume                        | Linux       |
| `SnapshotBtrfs`                        | Create a Btrfs snapshot                        | Linux       |
| `DeleteBtrfs`                          | Delete a Btrfs subvolume                       | Linux       |
| `MountAgentHarborFsFuse`               | Mount an AgentHarborFS FUSE filesystem         | Linux       |
| `UnmountAgentHarborFsFuse`             | Unmount an AgentHarborFS FUSE mount            | Linux       |
| `StatusAgentHarborFsFuse`              | Query status of a FUSE mount                   | Linux       |
| `MountAgentHarborFsInterpose`          | Mount AgentHarborFS via interpose daemon       | macOS       |
| `UnmountAgentHarborFsInterpose`        | Stop an interpose daemon                       | macOS       |
| `StatusAgentHarborFsInterpose`         | Query interpose daemon status                  | macOS       |
| `MountAgentHarborFsInterposeWithHints` | Mount interpose with socket/runtime hints      | macOS       |
| `LaunchAgentHarborFsSandbox`           | Launch a sandboxed process (chroot + Seatbelt) | macOS       |

### Response types

| Response                       | Description                                       |
| ------------------------------ | ------------------------------------------------- |
| `Success`                      | Operation completed                               |
| `SuccessWithMountpoint`        | Success, returns the mount path                   |
| `SuccessWithPath`              | Success, returns a filesystem path                |
| `SuccessWithList`              | JSON‑encoded list (e.g., snapshot names)          |
| `Error`                        | Error message string                              |
| `AgentHarborFsFuseStatus`      | FUSE mount status (pid, mountpoint, running)      |
| `AgentHarborFsInterposeStatus` | Interpose daemon status                           |
| `AgentHarborFsLaunchResult`    | Sandbox launch result (exit code, stdout, stderr) |

---

## Privileged operations

All filesystem operations run as root (or via `sudo -n` fallback):

### ZFS / Btrfs snapshot operations

- **ZFS**: `zfs list`, `zfs snapshot`, `zfs clone`, `zfs destroy -r`, `zfs set mountpoint=`, `zfs mount`, `zfs unmount`.
- **Btrfs**: `btrfs subvolume snapshot`, `btrfs subvolume delete -R`, `btrfs subvolume show`.
- **General**: `mkdir -p` for mount points, `chown -R` to set ownership to the requesting user.

### AgentHarborFS mount operations

- **FUSE** (Linux): Spawns `agentharborfs-fuse-host` as a child process with the target user's UID/GID. Creates tmpfs backstore mounts (`mount -t tmpfs`).
- **Interpose** (macOS): Spawns `agentharborfs-daemon` as a child process with the target user's UID/GID.

### macOS sandbox launch

The `LaunchAgentHarborFsSandbox` request triggers the full sandbox setup sequence — see [Sandbox launch flow](#sandbox-launch-flow-macos) below.

---

## Sandbox launch flow (macOS)

When the daemon receives a `LaunchAgentHarborFsSandbox` request, it performs the following sequence in a forked child process:

### 1. Input validation

- Decode argv, environment variables, and paths from UTF‑8.
- Validate the chroot path exists and is a directory (if chroot is requested).

### 2. Stdio setup

The daemon supports four PTY/stdio modes:

| Mode | Description                                                          |
| ---- | -------------------------------------------------------------------- |
| 0    | Inherit daemon's own stdio (TTY mode)                                |
| 1    | Use FDs received from CLI via `SCM_RIGHTS` (stdin/stdout/stderr)     |
| 2    | Daemon creates a PTY pair internally; relays via session socket      |
| 3    | CLI creates PTY pair and sends slave FD via `SCM_RIGHTS` (preferred) |

Mode 3 is preferred: the CLI retains the PTY master for interactive terminal I/O; the daemon only needs the slave FD for the workload's stdio. No relay loop runs in the daemon.

### 3. Fork and pre‑exec setup

In the forked child, before `execve()`:

1. **Chroot** — `chroot(path)` if `apply_chroot=true`. The path is the AgentHarborFS mount point or a prepared chroot environment.
2. **Chdir** — `chdir(working_directory)` relative to the chroot root.
3. **Setgid** — `setgid(target_gid)` to the requesting user's group.
4. **Setuid** — `setuid(target_uid)` to the requesting user. **This is the privilege drop point** — after this call the process can no longer regain root.
5. **Seatbelt** — If `apply_seatbelt=true`, build and apply a Seatbelt (SBPL) profile from the request's allow/deny lists:
   - `allow_read`, `allow_write`, `allow_exec` — path lists for Seatbelt file policy.
   - `deny_read` — paths explicitly denied.
   - `allow_unix_sockets` — paths for Unix socket access.
   - Network, `file-map-executable`, and `mmap-exec` policy flags.
   - Process‑info hardening flag.

6. **Clear environment** — `env_clear()` removes all inherited variables; only explicitly provided env vars are set.
7. **Exec** — the specified command replaces the process image.

### 4. Reply, then report the exit over the session socket

The daemon answers the `LaunchAgentHarborFsSandbox` request as soon as the
child is spawned, with a `MacosLaunchResult` whose `status` is `0` and whose
output is empty, or with `Error` when it refuses or fails before or at the
spawn. A reply is therefore the daemon's _acceptance_, not the workload's
result. It then connects to the request's session socket and, when the child
exits, sends a `TaskManagerMessage::ExitStatus` frame there after the output
relays have drained. A daemon that cannot connect to the session socket kills
the child. A child with no I/O for `AH_SANDBOX_TIMEOUT_SECS` (default 300
seconds) is killed (`SIGKILL`).

The CLI side follows from this
([Local-Sandboxing-on-macOS.md § 15](Local-Sandboxing-on-macOS.md#15-design--mechanics--architecture)):
it bounds only the wait for the reply and for the daemon to attach to the
session socket, never the workload's run, and it runs the command with its
local launcher only when the daemon provably started nothing.

### 5. Cleanup

On child exit (or timeout):

- Exit status sent to the CLI over the session socket (`ExitStatus`).
- Session unregistered from `ActiveSessions`.
- Chroot directory cleanup spawned as a background async task.

---

## Session management

### Active session tracking

The daemon maintains an `ActiveSessions` registry:

```
ActiveSessions {
    pids: HashSet<u32>,              // PIDs of running sandboxed processes
    chroot_paths: HashMap<u32, PathBuf>,  // PID → chroot path for cleanup
}
```

- `register(pid, chroot_path)` — called when a sandbox process is spawned.
- `unregister(pid)` — called on process exit; triggers async chroot cleanup.
- `get_pids()` — used during shutdown to enumerate processes that need termination.

### Crash recovery

If the daemon crashes:

- Orphaned sandboxed processes continue running (no automatic cleanup).
- Chroot mount points may remain.
- The start script removes stale socket files before relaunching.
- Manual cleanup may be needed for orphaned chroot environments.

> **Note**: There is no persistent session state. On restart, the daemon has no knowledge of previously running sessions. Orphan detection and cleanup should be handled by the start/restart scripts or an external health monitor.

---

## Platform differences

| Aspect                 | Linux                                      | macOS                                              |
| ---------------------- | ------------------------------------------ | -------------------------------------------------- |
| **Sandbox setup**      | User namespaces (no daemon involvement)    | Daemon performs chroot + privilege drop + Seatbelt |
| **Filesystem overlay** | FUSE (`agentharborfs-fuse-host`)           | Interpose (`agentharborfs-daemon`) or FSKit        |
| **Snapshot backends**  | ZFS and Btrfs                              | ZFS (and AgentHarborFS in‑memory)                  |
| **Backstore**          | tmpfs via `mount -t tmpfs`                 | APFS RAM disk via `hdiutil`/`diskutil`             |
| **FUSE helpers**       | `fusermount3` (NixOS: `/run/wrappers/bin`) | N/A                                                |
| **System service**     | Not yet implemented                        | LaunchDaemon (`install`/`uninstall` subcommands)   |
| **PTY/sandbox launch** | Not used (namespaces handle isolation)     | Full `LaunchAgentHarborFsSandbox` support          |

---

## Security considerations

### Input validation gaps

- **Path traversal**: Paths received from clients are not canonicalized before use. Symlink resolution and `..` traversal are delegated to the underlying tools (`zfs`, `btrfs`, `chroot`). For `chroot`, the path is validated as an existing directory but not canonicalized.
- **UTF‑8 handling**: `String::from_utf8_lossy()` is used, which silently replaces invalid bytes rather than rejecting malformed input.
- **No length limits**: Path strings have no explicit bounds checking beyond what the OS enforces.

### Recommendations

1. **Socket permissions** — Restrict to a dedicated group in production (`0o770` with `agentharborfs` group). Requested identities are already authorised against the peer credentials ([Requested identities are authorised against the peer](#requested-identities-are-authorised-against-the-peer)).
2. **Path canonicalization** — Canonicalize all paths before performing privileged operations (especially `chroot`). Reject paths containing `..` components or dangling symlinks.
3. **Rate limiting** — Add connection rate limiting or per‑user concurrency caps to prevent resource exhaustion.
4. **Orphan cleanup** — Implement a persistent session registry (e.g., PID file directory) so that a restarted daemon can detect and clean up orphaned sessions and chroot environments.
5. **Audit logging** — Log all privileged operations with the requesting user's identity (from socket peer credentials) for security audit trails.
6. **Input rejection** — Use strict UTF‑8 validation (reject rather than replace invalid bytes). Enforce path length limits.
