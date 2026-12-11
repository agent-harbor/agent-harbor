<!-- cspell:words gids getpwnam getgrnam overflowuid overflowgid PEERGROUPS peergroups PEERPIDFD getgrouplist xucred reuid regid usedbysnapshots -->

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

### Teardown requests are authorised by the daemon's records

`UnmountAgentHarborFsFuse` and `UnmountAgentHarborFsInterpose` name what to stop by a mount point or socket path, not by an identity. The daemon decides from its own records, never from the path: each FUSE host and interpose session it started remembers the uid it was started for (the mount request's `uid`, authorised above), and only that uid, a root peer, or the daemon itself (its shutdown) may stop it (`TeardownAuthority` in `crates/ah-fs-snapshots-daemon/src/teardown_authority.rs`). A peer whose credentials could not be read acts only for the daemon's own effective uid.

- A request naming a host or session started for another uid is refused, and nothing is stopped.
- A FUSE request naming a mount point the daemon started no host at is refused. An interpose request naming a socket with no running session succeeds without doing anything, since the session is already gone.
- A request naming nothing (an older client's "every session") stops only the hosts or sessions the requester may stop.

The refusal is an `Error` response that begins `unmount refused:`. Before 2026-12-11 any peer could stop any user's FUSE host or interpose session, or all of them at once (`issues/2026-12-10-the-root-daemon-unmounts-whatever-is-mounted-at-a-fuse-callers-mount-point.org`).

Per-principal scoping of the ZFS dataset allowlist by socket credentials is
planned in [Per-principal ZFS dataset scoping](#per-principal-zfs-dataset-scoping).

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

### ZFS clone mountpoints

The daemon mounts every ZFS clone below one root, `ah_domain_types::ZFS_CLONE_MOUNT_ROOT`, in a directory for the uid that requested it: `<root>/<uid>/<component>`, where `<component>` is `zfs_clone_mount_component(dataset)` (a sanitized prefix of the dataset name and its full SHA-256). The uid is the requesting peer's (`SO_PEERCRED`, `getpeereid`). For a peer whose credentials could not be read, it is the daemon's own.

| Path                                    | Owner             | Mode                                                                                                         |
| --------------------------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------ |
| `<root>`                                | the daemon (root) | 0711                                                                                                         |
| `<root>/<uid>`                          | the daemon (root) | 0700, plus the POSIX ACL entry `user:<uid>:r-x` (Linux), so `stat` shows 0750; 0700 for the daemon's own uid |
| `<root>/<uid>/<component>` (mountpoint) | the daemon (root) | 0755                                                                                                         |

The roots are `/run/agentharborfsd-clones` on Linux, `/private/var/run/agent-harbor-clones` on macOS, and `/var/run/agentharborfsd-clones` elsewhere.

- Each root sits beside the daemon's socket directory (`/run/agentharborfsd`, `/var/run/agent-harbor`), never above or inside it, and nothing but clone mountpoints lives below it: no socket, token or state file. A sandbox can therefore expose one session's clone without exposing the socket, and the socket without the clones.
- Every daemon that mounts clones runs as root, the development test daemon included. Its socket lives in the user's `XDG_RUNTIME_DIR`, but it mounts clones under the same root, never below a directory a user owns.
- The daemon creates each level through its parent's descriptor (`mkdirat`, then `openat` with `O_NOFOLLOW`). It refuses a level that exists but is not its own, that others may write, or that has another file system mounted over it.
- Only `<uid>` and root may list `<root>/<uid>` or enter the clones in it. Another uid may do neither. `<uid>` itself may not create, rename or remove anything there. That is why the directory is the daemon's, with an ACL entry, rather than `<uid>`'s own. `zfs mount` resolves a clone's mountpoint by path and follows symbolic links, so a uid that could write its directory could swap a mountpoint for a link just before the mount, and root would mount the clone over any directory on the host.
- When the ACL cannot be set (a file system without POSIX ACLs), the daemon refuses to mount the clone, rather than mount it where no uid, or every uid, could reach it. macOS has no POSIX ACLs. There the directory is 0711, so any user who can compute a clone's path can still enter it.
- A replay of `CloneZfsOwned` adopts an existing clone only when its local AH identity (owner, branch, lease, lifecycle) matches the request's, and its mountpoint is in the requester's own directory. A clone that is not mounted yet, or that a daemon from before 2026-12-10 mounted at `/tmp/ah-zfs-clones/<component>`, is mounted there instead. A clone mounted for another uid is refused, and is neither moved nor mounted.
- The ZFS provider accepts a clone mountpoint only at `<root>/<its effective uid>/<component>`.

Two sessions of one uid are not separated by these modes. The sandbox must hide every other clone below the root from a session (`issues/2026-12-10-any-local-user-can-squat-the-zfs-clone-mount-root-in-tmp-and-stop-every-clone-mount.org`).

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

---

## Planned Changes

### Per-principal ZFS dataset scoping

[status:approved] Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by
rq-reform-mgr). Not yet implemented.

**Problem.** Today the ZFS allowlist is one flat list
(`--allowed-zfs-dataset`, the NixOS option
`services.agent-harbor.snapshotDaemon.allowedZfsDatasets`), and every peer that
can connect to the socket may use every entry. Connecting is gated by the
socket's group (`snapshotDaemon.accessGroup`; `allowedUsers` only adds users to
that group), so access is all-or-nothing. A host whose list must hold a dataset
that carries user homes or service databases cannot give a less trusted account,
such as a CI sandbox account, only a dataset of its own: adding the account to
the access group hands it the large dataset too. Running a second daemon
instance is not an acceptable way around that. This section makes each allowed
dataset name the principals that may use it.

**The sandbox principle.** Under
[Agent Harbor Sandboxing Strategies §3.1](Agent-Harbor-Sandboxing-Strategies.md#31-the-sandbox-never-blocks-development-progress-statusapproved),
a sandbox launch also asks the daemon to branch every mounted
dataset that the launching user can write, so that writes outside the
workspace land in a discard branch
([Local Sandboxing on Linux §5.5](Local-Sandboxing-on-Linux.md)). Most of
those datasets are on no allowlist: a user's home dataset, a shared dataset
with a world‑writable directory. The allowlist, which an operator writes by
hand, cannot enumerate them. So this section has two parts: the allowlist
scoping below, for the datasets an operator names, and
[Discard branches of writable datasets](#discard-branches-of-writable-datasets),
a narrower authority that the daemon grants from the principal's own write
access, verified by the daemon itself.

**Non-goals.** Btrfs paths (`--allowed-btrfs-path`) keep their flat meaning in
this change (see Open Questions). The socket gate, the owned-resource rules and
the authorization of the requests that name no dataset are unchanged.

#### Terms

- **Principal**: what the daemon authorizes, derived from the peer's socket
  credentials: a uid, a primary gid and a set of supplementary gids.
- **Flat entry**: an allowlist entry that names no principal. It means what
  every entry means today: any peer that passed the socket gate.
- **Scoped entry**: an allowlist entry that names one or more users or groups.
  Only those principals may use it.
- **Scope of a principal**: the union of the flat entries and the scoped
  entries that name the principal.

#### Configuration shape

**Daemon flags.** `--allowed-zfs-dataset <DATASET>` (repeatable) keeps its
exact meaning and becomes the flat entry. A new repeatable flag adds scoped
entries:

```text
--allowed-zfs-dataset-for <PRINCIPAL>=<DATASET>

PRINCIPAL := user:<name> | group:<name> | uid:<number> | gid:<number>
```

- `=` separates the principal from the dataset because neither a dataset name
  (the characters `[A-Za-z0-9_.:-]` and `/`) nor an account name can contain
  it. `:` cannot be the separator, because dataset names may contain it.
- The same dataset may appear in several `--allowed-zfs-dataset-for` flags; its
  principals are their union.
- `user:` and `group:` names are resolved to ids once, at startup
  (`getpwnam`, `getgrnam`). A name that does not resolve makes the daemon
  **refuse to start**, naming the flag. A scoped entry that silently granted
  nothing would surface much later, as a refusal naming an account the operator
  believes is configured; a start failure shows in the service manager's status
  when the configuration is applied. `uid:` and `gid:` take a number and need
  no resolution, for ids no account database names.
- The daemon also refuses to start when a dataset appears both as a flat entry
  and in a scoped entry (the scoping would be void), when a `<DATASET>` fails
  the dataset-name validation requests already get, or when a principal names
  the kernel overflow uid or gid (`/proc/sys/kernel/overflowuid`,
  `overflowgid`). An id with no mapping into the daemon's user namespace reads
  as the overflow id, so it identifies no one.
- There is no configuration file. Flags work unchanged in the packaged systemd
  and OpenRC units (`AH_FS_SNAPSHOTS_DAEMON_OPTS`) and in the NixOS
  `ExecStart`, and they add no root-owned file whose permissions would become
  part of the policy.
- The policy is read at startup only. A changed policy takes effect when the
  daemon next starts: under socket activation, after its idle exit
  (`--idle-exit-after`) or an explicit restart. **Narrowing** a principal's
  scope is therefore not applied to a daemon that is already running; an
  operator who revokes access restarts the service.

**NixOS module.** Each element of `snapshotDaemon.allowedZfsDatasets` is either
a string (a flat entry, today's meaning) or an attribute set:

```nix
services.agent-harbor.snapshotDaemon = {
  accessGroup = "agent-harbor";
  allowedUsers = [ "<operator>" "<ci-user>" ];
  allowedZfsDatasets = [
    # Flat: every member of accessGroup, as today.
    "<pool>/<shared-dataset>"
    # Scoped: only the named users and groups.
    { dataset = "<pool>/<large-dataset>"; users = [ "<operator>" ]; groups = [ "<admins>" ]; }
    { dataset = "<pool>/<ci-dataset>"; users = [ "<ci-user>" ]; }
  ];
};
```

- Type: `listOf (either nonEmptyStr (submodule { dataset; users; groups; }))`.
  `users` and `groups` are lists of account names (`accountNameType`) that
  default to `[ ]`.
- A string renders `--allowed-zfs-dataset <dataset>` exactly as today, so a
  configuration made only of strings produces a byte-identical `ExecStart`, and
  an existing host changes nothing.
- An attribute set renders one `--allowed-zfs-dataset-for user:<u>=<dataset>`
  per user and one `--allowed-zfs-dataset-for group:<g>=<dataset>` per group.
- Assertions: every `dataset` passes the existing `isZfsDataset` check; an
  attribute set whose `users` and `groups` are both empty fails evaluation (a
  flat entry is spelled as a string, so an empty set is never read as
  "everyone"); a dataset may not appear both as a string and in an attribute
  set; a `dataset` may not contain the provider's sibling marker `-ah_`.
- `allowedUsers` and `accessGroup` keep their meaning: they control who can
  connect. Naming a user in a scoped entry does **not** add it to the access
  group. The module emits a `warnings` entry for a user named in a scoped entry
  that is neither in `allowedUsers` nor in
  `users.groups.<accessGroup>.members`, because such a user cannot reach the
  daemon at all. Membership managed outside the module, for example through a
  directory service, makes that warning a false alarm, which is why it is not
  an assertion.
- The empty list keeps emitting the explicit deny-all value.
- The module's start-up preflight, which already checks the packaged daemon's
  `--help` for `--allowed-zfs-dataset`, also requires
  `--allowed-zfs-dataset-for` whenever a scoped entry is configured, and fails
  the start with a message saying the package is too old. A scoped entry is
  never degraded to a flat one for an older daemon, because that would widen
  it.

#### Identifying the principal

The daemon captures the peer's credentials once per connection, at accept, and
uses them for every request on that connection:

- **uid and primary gid** from `SO_PEERCRED`, as today (`PeerCred`).
- **Supplementary groups** from `SO_PEERGROUPS` (Linux 4.13 and later), which
  returns the groups the kernel recorded for the peer **at `connect()`**: the
  same snapshot `SO_PEERCRED` reports.

Neither `/proc/<pid>/status` nor `getgrouplist` is used:

- `/proc/<pid>/status` reads the groups of whatever process holds that pid
  **now**. The connecting process may have exited and its pid been reused by a
  process of another, possibly more privileged, user; it may have handed the
  connected socket to another process; or it may have changed its groups after
  connecting. Each of these attributes the wrong groups to the connection. A
  pidfd (`SO_PEERPIDFD`) removes the reuse race but still reads the current
  groups, not those at connect.
- `getgrouplist` reads the **group database**, not the process's credentials.
  It grants a group the process has dropped (a sandbox that clears its
  supplementary groups to shed authority would get it back), it disagrees with
  the socket gate, which the kernel checks against the process's credentials,
  and it makes a root daemon depend on name-service lookups (directory
  services, their timeouts) on every connection.

`SO_PEERGROUPS` agrees with the socket gate by construction: the kernel
checked the socket's permissions against the same credentials when it accepted
the connection.

**User namespaces.** Both options translate the peer's ids into the daemon's
user namespace, the initial one for the system service. A process that is root
inside a sandbox's user namespace is reported as the host account that owns
the namespace, so a sandboxed agent is the same principal as the user who
launched it and cannot claim more. An id with no mapping reads as the overflow
uid or gid, which matches no entry (see above). The connecting pid is not used
for authorization, so pid namespaces do not matter.

**When credentials are unavailable.** If `SO_PEERCRED` fails, the principal is
unidentified: only flat entries apply, and every scoped entry is refused. If
only `SO_PEERGROUPS` fails, the principal is the uid and primary gid alone, and
`group:` entries match the primary gid only. Both cases fail toward fewer
permissions and log at `warn`.

**macOS.** The daemon reads `LOCAL_PEERCRED` (`struct xucred`: the uid and the
groups captured at connect, which the kernel truncates to 16) instead of
`getpeereid`. A peer whose group list was truncated matches `group:` entries
only through the groups it reports.

**Root.** A peer with uid 0 is authorized for every configured entry, flat or
scoped, and never beyond them. Root could run `zfs` itself, but the allowlist
stays the daemon's own boundary, as today.

#### Authorization

A **dataset-naming request** is permitted only when every dataset it names, and
every dataset the daemon derives from it and then changes, is within the scope
of the requesting principal. A dataset is within an entry when it is:

- the entry's dataset itself, or a snapshot of it (`<dataset>@…`);
- a descendant (`<dataset>/…`);
- a sibling clone or branch: `<dataset>-…` for a flat entry (unchanged), but
  only `<dataset>-ah_…` for a scoped entry. The provider names its sibling
  datasets `-ah_clone_…` and `-ah_branch_…`, and the narrower rule keeps a
  scoped entry for `<pool>/<ci>` from covering another principal's
  `<pool>/<ci>-other`.

`CreateZfsOwned` keeps its narrower rule: a strict descendant of an entry in
scope. An entry covers all its descendants whatever other entries say; there
are no carve-outs. A connection has one principal, so a request that names two
datasets (a snapshot and the clone made from it) is refused when either is
outside that principal's scope.

| Request                                                                            | Datasets checked                                                                                                        |
| ---------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `ListZfsSnapshots`                                                                 | the dataset                                                                                                             |
| `ZfsListSnapshot`                                                                  | the snapshot's dataset                                                                                                  |
| `SnapshotZfsOwned`                                                                 | the source and the snapshot                                                                                             |
| `CloneZfsOwned`                                                                    | the source snapshot and the clone                                                                                       |
| `CreateZfsOwned`                                                                   | the new dataset (strict descendant)                                                                                     |
| `DeleteZfsOwned`, `UnmountZfsOwned`                                                | the target                                                                                                              |
| `DeleteZfsExact`, `UnmountZfsExact`, `ConfirmZfsAbsentExact`                       | the target                                                                                                              |
| `PrepareZfsCloneTeardownExact`                                                     | the target and, before any change, every dataset it would promote or delete (the promoted clone, snapshots, the origin) |
| `RenewZfsLease`                                                                    | every target                                                                                                            |
| `ValidateZfsDataset`, `ValidateZfsOwnedProtocol`, `ValidateZfsOwnedCreateProtocol` | the dataset, for this principal                                                                                         |
| `CloneZfs`, `SnapshotZfs`, `DeleteZfs`, `SetMountpointZfs`, `UnmountZfs` (legacy)  | none: still refused unconditionally                                                                                     |

The validation requests answer **for the requesting principal**, so ZFS
auto-detection in `ah` stops offering ZFS for a dataset the user may not use,
as it already does for a dataset outside the allowlist.

**Requests that name no dataset** need only the socket gate, as today, and keep
their existing per-request checks: `Ping`; the AgentHarborFS FUSE and interpose
requests (`MountAgentHarborFsFuse`, `UnmountAgentHarborFsFuse`,
`StatusAgentHarborFsFuse`, `MountAgentHarborFsInterpose`,
`MountAgentHarborFsInterposeWithHints`, `UnmountAgentHarborFsInterpose`,
`StatusAgentHarborFsInterpose`); `LaunchAgentHarborFsSandbox`,
`RegisterDecisionToken` and `RunElevated`, which already tie the target uid to
the peer or to a decision token; `ResetFskit` and `RecoverAgentHarborFsWedge`
(macOS); and the Btrfs requests, which keep the flat Btrfs allowlist.

**Exhaustive classification.** One function classifies requests: it matches
every `Request` variant without a wildcard arm and returns the datasets to
check, or none. A new variant does not compile until it is classified.

**The ownership rules are kept.** Scope is checked first and the owned-resource
rules after it, unchanged: destructive and lease requests still act only on
resources whose locally set `ah:owner` and `ah:lifecycle` match (and, for the
exact requests, `ah:branch` and `ah:lease-id`). `ah:owner` names the
deployment, not a principal, so two principals that share an entry can still
tear down each other's owned resources in it. Principals with disjoint scopes
cannot reach each other's resources at all.

**Unrestricted mode.** `--unrestricted` still applies only when no ZFS entry of
either kind is configured.

#### Discard branches of writable datasets

[status:approved] Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by
rq-reform-mgr). Not yet implemented.

**What is branched, and who asks.** At sandbox startup the launcher, running
as the launching user, discovers the mounted datasets that user can write,
each with a **witness**: a directory in the dataset that the user can write
(Local Sandboxing on Linux §5.5, "Discovery"). It sends them in one
`BranchDiscardDatasets { sandbox, entries: [{ dataset, mountpoint, witness }] }`
request over its own connection. The principal is the connection's, from
`SO_PEERCRED` and `SO_PEERGROUPS` as above. Nothing in the request names a
uid. The daemon answers with one result per entry: a branch, or the reason
it refused that entry, in which case the launcher overlays the mount instead
(§5.5). One refused entry never fails the launch.

**When the daemon branches a dataset.** Every check holds, each made by the
daemon itself:

1. **The host opted in.** The dataset is in a pool named by
   `--discard-branch-pool <POOL>` (repeatable; NixOS
   `snapshotDaemon.discardBranches.pools`). With no pool named, the daemon
   refuses every entry and sandboxes use overlays. This is a new privileged
   power, branching datasets that no allowlist names, so a host turns it on
   explicitly.
2. **The dataset is what the launcher says.** It is mounted, in the daemon's
   view of the mount table, at the `mountpoint` the request names, and it is
   a filesystem dataset, not a snapshot, a volume or a clone the daemon made
   for a sandbox (`ah:lifecycle` set).
3. **The principal can write it.** The daemon opens the witness beneath the
   mount point (`openat2` with `RESOLVE_BENEATH`, `RESOLVE_NO_SYMLINKS` and
   `RESOLVE_NO_MAGICLINKS`, `O_PATH | O_DIRECTORY`), requires the directory's
   device to be the dataset's own (a witness on a nested mount does not
   count), and checks write access **as the principal**: a short‑lived child
   process takes the peer's uid, primary gid and supplementary groups
   (`setgroups`, `setresgid`, `setresuid`) and calls
   `faccessat(fd, "", W_OK, AT_EMPTY_PATH | AT_EACCESS)`. Mode bits, ACLs and
   group membership are evaluated by the kernel exactly as for the user's own
   write. The launcher's own probe is never trusted.
4. **No operator decision gives the dataset to someone else.** When the
   dataset or an ancestor is in a scoped allowlist entry
   (`--allowed-zfs-dataset-for`) that does not name the principal, the entry
   is refused, even when a witness exists: the operator has said whose
   dataset it is. A flat entry, or no entry, leaves the decision to check 3.
5. **The bounds hold.** The request's entries are at most
   `--discard-branch-max-per-launch` (default 16), and the principal's live
   discard branches stay at most `--discard-branch-max-per-principal`
   (default 64). A dataset with a `quota` refuses a branch when its free
   space under that quota is below `--discard-branch-min-free` (default 1 GiB),
   because the branch's snapshot is charged to the dataset (`usedbysnapshots`
   counts against `quota`) and could fill the quota of the people who own it.

**How it is branched.** All accepted datasets are snapshotted in one atomic
`zfs snapshot`, so they share one point in time. Each is then cloned as
`<dataset>-ah_discard_<sandbox>` with `canmount=noauto`, the locally set
properties `ah:lifecycle=discard`, `ah:sandbox=<id>` and
`ah:owner-uid=<principal uid>`, and the snapshot carries the same. The daemon
mounts the clone in a private, root‑owned `0700` staging directory with
`nosuid` and `nodev`, takes a detached copy (`open_tree(OPEN_TREE_CLONE)`),
unmounts the staging mount, and passes the detached mount to the launcher
over the connection (`SCM_RIGHTS`). The launcher attaches it over the
original mount point inside the sandbox's mount namespace only. The clone is
never mounted where another user could reach it. Files keep their owners and
modes, so the sandbox can read and write in the branch exactly what the user
could on the host, and nothing more.

**What a discard branch can never do.** The source dataset is never changed:
no rollback, rename, promote, property change or destroy. A discard branch
is never promoted, renamed or exposed through another request. Only its
creator destroys it: `DestroyDiscardBranches { sandbox }` acts only on
resources whose `ah:owner-uid` is the peer's uid and whose `ah:sandbox`
matches (root may destroy any), and the orphan reclaim at startup destroys
discard branches whose sandbox no longer exists.

**How this protects one user's datasets from another's sandboxes.**

- A principal branches only datasets it can write, as checked by the kernel
  against its own credentials. Another user's private dataset (a home
  directory with mode `0700`) has no directory the principal can write, so
  it is never branched for that principal, and its path in the sandbox stays
  as the host has it.
- A dataset an operator scoped to other principals is never branched, even
  where the principal could write a directory in it.
- A branch of a shared dataset shows the principal only what the host's
  permissions already show it, mounted `nosuid` and `nodev`, in its own
  mount namespace.
- Branches are destroyed only by their creator, and the per‑principal caps
  and the quota rule keep one user's sandboxes from exhausting a dataset or
  pool that others use.
- What a discard branch cannot hide: its snapshot is visible in the dataset's
  `.zfs/snapshot` directory to every user who can read the dataset, as a
  point‑in‑time copy with the same permissions; it reveals no file content
  those users could not already read at that moment.

**Cost.** For a launch that branches N datasets, the daemon creates N
snapshots and N clones and later destroys both: 2N objects per sandbox, and
2NM on a host running M sandboxes. On a file‑backed test pool the one atomic
snapshot is cheap, while each clone and each teardown take a large fraction
of a second, growing linearly with N, so N is what the caps bound. The
method, to repeat on a target host's test dataset: create N child datasets,
time one `zfs snapshot` of all N, N `zfs clone`s, then N clone and snapshot
destroys, for N = 1, 8, 32. Space: a clone is free until written, and its
snapshot pins only the blocks the host frees on the source while the sandbox
lives. Each sandbox's status reports, per branch, the snapshot's `used` and
the clone's `written`. Listing time and transaction‑group sync time grow with
the pool's object count, which is one more reason for the global bound
`--discard-branch-max-live` (default 512).

**Tests that gate it.** Each fails on the current tree, which has no such
request, and passes after.

Unit tests in `crates/ah-fs-snapshots-daemon`:

- `discard_branch_requires_a_named_pool`
- `discard_branch_refuses_a_witness_on_a_nested_mount_or_through_a_symlink`
- `discard_branch_access_is_checked_with_the_peers_credentials` (the check
  runs in a child with the peer's uid, gid and groups; a group‑writable
  witness passes only with the group)
- `scoped_entry_for_another_principal_refuses_a_discard_branch`
- `discard_branch_caps_per_launch_per_principal_and_live`
- `discard_branch_quota_rule_refuses_below_min_free`
- `discard_branches_are_destroyed_only_by_their_creator`
- `every_request_variant_is_classified` covers the two new requests.

Integration tests in
`crates/ah-fs-snapshots-daemon/tests/discard_branches.rs`, on the ZFS test
dataset only, with the root daemon and the two numeric principals of the
scoping tests:

- `each_principal_branches_its_own_writable_dataset`: the test creates two
  child datasets owned by principals A and B, each `0700`. A branches its
  own and receives a mount whose writes do not reach the source. Negative
  control: A's request for B's dataset is refused, and nothing of B's is
  snapshotted.
- `a_shared_dataset_with_a_world_writable_directory_is_branched`: a root‑owned
  child dataset with a sticky `1777` directory is branched for A, with that
  directory as the witness.
- `a_forged_witness_is_refused`: a symlink in A's dataset pointing into B's
  dataset, and a witness on a dataset mounted inside A's, are both refused.
- `another_principal_cannot_destroy_a_discard_branch`: B's
  `DestroyDiscardBranches` for A's sandbox destroys nothing; A's does.
- `no_branch_is_mounted_where_another_user_can_reach_it`: while A's branch
  lives, no mount of it appears in the host's mount table.

#### Errors, logging and metrics

- A refusal is a `Response::Error` whose message names the refused dataset and
  the principal (`uid <n> (<name>)`, `gid <n>` and the supplementary gids),
  lists the datasets **this principal** may use, and says which configuration
  grants a dataset to a principal (`--allowed-zfs-dataset-for`, or a scoped
  `allowedZfsDatasets` entry on NixOS). It does not list entries scoped to
  other principals: that would disclose the host's datasets and accounts to a
  peer that was refused them.
- Every refusal logs at `warn` with `operation = "dataset_restriction_denied"`,
  the existing event, so existing log searches keep working. Its fields are
  `dataset`, `request`, `peer_uid`, `peer_gid`, `peer_groups`,
  `principal_source` (`peercred+peergroups`, `peercred` or `unavailable`) and
  the whole configured policy. Only root can read the daemon's log, so it may
  hold what the message withholds.
- A permitted dataset-naming request logs the matched entry at `debug`.
- At startup the daemon logs each entry with its resolved principals at `info`.
- The daemon exports no metrics today, and this change adds none.

#### Tests that gate the change

Each is written first and fails on the current tree.

Unit tests of the policy, as a pure function of the principal, the request and
the entries, in `crates/ah-fs-snapshots-daemon`:

- `flat_entry_authorizes_every_connected_peer`
- `user_entry_authorizes_only_that_uid`
- `group_entry_matches_the_primary_or_a_supplementary_gid`
- `scoped_entry_covers_snapshots_descendants_and_ah_siblings_only`: a scoped
  `<pool>/<a>` refuses `<pool>/<a>-other` and permits `<pool>/<a>-ah_clone_1`
- `root_peer_is_bounded_by_the_union_of_entries`
- `unidentified_peer_matches_only_flat_entries`
- `peer_without_groups_matches_group_entries_by_primary_gid_only`
- `overflow_ids_match_no_entry`
- `clone_requires_snapshot_and_clone_in_the_peers_scope`
- `teardown_prepare_refuses_a_promotion_outside_the_peers_scope`
- `every_request_variant_is_classified` (table-driven over every variant)
- `refusal_names_dataset_and_principal_and_hides_other_principals_entries`
- `scoped_flag_parsing_rejects_malformed_principals_and_datasets`
- `unresolvable_principal_name_refuses_startup`
- `dataset_both_flat_and_scoped_refuses_startup`

Daemon integration tests in
`crates/ah-fs-snapshots-daemon/tests/dataset_scoping.rs`, on the ZFS test pool
([Test-Filesystem.md](../Test-Filesystem.md)). The test starts its own root
daemon through the same `sudo` route `scripts/start-ah-fs-snapshots-daemon.sh`
uses, on a private socket, with scoped entries for two descendants of the test
dataset that it creates. It connects through real sockets as two principals
with numeric ids that no account uses, each client started with
`sudo -n setpriv --reuid … --regid … --clear-groups` (or `--groups` for the
group case). `SO_PEERCRED` and `SO_PEERGROUPS` are thus exercised as in
production, and no test account has to exist. Like the other real-ZFS tests,
it fails rather than skips when the test dataset or `sudo` is missing.

- `two_principals_each_use_only_their_own_dataset`: each principal snapshots,
  clones, renews and deletes on its own dataset through the owned requests;
  each of those requests is refused on the other's dataset with a message
  naming the dataset and the principal; `ValidateZfsOwnedProtocol` answers
  accordingly.
- `group_principal_is_read_from_peer_groups`: a client whose supplementary
  groups include the scoped group may use its dataset; the same uid connecting
  without that group may not.
- `flat_allowlist_behaviour_is_unchanged`: with only `--allowed-zfs-dataset`,
  both principals may use the dataset, as today.

NixOS module tests, in the `agent-harbor/nixpkgs` fork's
`nixos/tests/agent-harbor.nix`, beside its existing `evaluationSucceeds`
assertions and fake-daemon argument checks:

- a configuration of strings renders the same daemon arguments as before;
- a scoped entry renders one `--allowed-zfs-dataset-for` per user and group;
- evaluation fails for an entry with no users and no groups, an invalid
  `dataset`, a dataset both flat and scoped, and a `dataset` containing `-ah_`;
- the preflight fails the start when a scoped entry is configured and the
  packaged daemon's `--help` lacks `--allowed-zfs-dataset-for`.

#### Open Questions

- **Decision Needed:** Should Btrfs paths (`--allowed-btrfs-path`,
  `allowedBtrfsPaths`) get the same scoping now, for symmetry, or stay flat
  until a host needs it? Under the sandbox principle, Btrfs discard branches
  (writable subvolume snapshots) take the same witness check as ZFS ones
  whatever is decided here. Options: (a) keep the Btrfs allowlist flat and
  apply the witness check to Btrfs discard branches [recommended]; (b) also
  scope the Btrfs allowlist now.

- **Decision Needed:** Should flat entries also narrow their sibling rule from
  `<dataset>-…` to `<dataset>-ah_…`? That closes the same over-breadth for flat
  entries, but changes behaviour on existing hosts.

- **Decision Needed:** Should the daemon record the creating principal on the
  resources it creates (a locally set `ah:` property) and require that
  principal for destructive requests, so principals that share an entry cannot
  tear down each other's resources? Discard branches already do
  (`ah:owner-uid`). Options: (a) extend `ah:owner-uid` to every owned resource
  [recommended: one rule, and the sandbox principle multiplies the resources
  principals share a pool with]; (b) discard branches only.

- **Decision Needed:** Should a policy change apply without a restart (a policy
  file re-read on a signal), so that revoking access waits neither for the idle
  exit nor for a restart that ends live mounts?

- **Decision Needed:** Discard branches are off until an operator names a
  pool (`--discard-branch-pool`). Options: (a) off by default, sandboxes use
  overlays until a pool is named [recommended: it is a new privileged power,
  and the overlay fallback never blocks a write]; (b) on for every pool that
  holds an allowlisted dataset; (c) on for every pool.

- **Decision Needed:** A dataset with a `quota` close to full: (a) refuse its
  discard branch below `--discard-branch-min-free` and overlay it instead
  [recommended]; (b) branch it anyway, and let the snapshot's space count
  against the quota while the sandbox lives.

- **Resolved finding:** `MountAgentHarborFsFuse` took the FUSE host's `uid`
  and `gid` from the request without tying them to the peer. The daemon now
  authorizes the requested identity against the peer's credentials, as
  `LaunchAgentHarborFsSandbox` does.
