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

| Request                                | Identity fields            | What the daemon does as that identity                                                                 |
| -------------------------------------- | -------------------------- | ----------------------------------------------------------------------------------------------------- |
| `LaunchAgentHarborFsSandbox`           | `uid`, `gid`               | Executes the sandboxed child after `setgid`/`setuid` (macOS).                                         |
| `RegisterDecisionToken`                | `run_as_uid`, `run_as_gid` | Binds a single-use elevation capability to the identity (root and the daemon's own user only, below). |
| `MountAgentHarborFsFuse`               | `uid`, `gid`               | Gives the mount point to the identity and runs the FUSE host (privileges dropped to the identity).    |
| `MountAgentHarborFsInterpose`          | `uid`, `gid`               | Gives the runtime directory to the identity and runs `agentharborfs-daemon` as the identity.          |
| `MountAgentHarborFsInterposeWithHints` | `uid`, `gid`               | As `MountAgentHarborFsInterpose`.                                                                     |
| `ResolveUserRoot`                      | `uid`, `gid`               | Makes and names the identity's per-user root (below); a peer without credentials is refused.          |

`RunElevated` also carries `run_as_uid`/`run_as_gid`. It is authorised by its single-use decision token, which must bind exactly that identity; the token's registration is the request that passes the rule above, so `RunElevated` cannot reach an identity its registrant could not name. Both requests are further limited to root and the daemon's own user ([Elevation is armed only by the daemon's own user or root](#elevation-is-armed-only-by-the-daemons-own-user-or-root)). The other requests carry no caller-chosen identity. The owned and exact ZFS requests (`CreateZfsOwned`, `SnapshotZfsOwned`, `CloneZfsOwned`, `DeleteZfsOwned`, `DeleteZfsExact`, …) carry a `ZfsResourceIdentity` or a policy of AH labels, not a uid or gid; the labels select a resource but authorise nothing, and the daemon binds each such request to the peer's uid instead ([Owned ZFS resources belong to the uid that created them](#owned-zfs-resources-belong-to-the-uid-that-created-them)). The requests that chown a result back to the caller (`CreateZfsOwned`, `CloneBtrfs`, `SnapshotBtrfs`) use the peer credentials themselves.

This is the rule the daemon has always stated for sandbox launches. Before 2026-12-01 it was applied only to `LaunchAgentHarborFsSandbox` and (uid only) `RegisterDecisionToken`; the FUSE and interpose mounts used the requested identity unchecked, so a peer able to open the socket could have the root daemon run a FUSE host as root or an interpose daemon as another user (`issues/2026-12-01-the-snapshot-daemon-runs-fuse-and-interpose-hosts-as-whatever-uid-the-request-names.org`).

Clients therefore name an identity they hold. A non-root AgentHarborFS client names its effective uid, and the workspace directory's group when it holds that group (as its effective gid, or on Linux as a supplementary group), otherwise its effective gid. A root client names the workspace directory's owner, as before. The macOS sandbox launch and the FUSE helpers name the caller's effective uid and gid.

Per-principal scoping of the ZFS dataset allowlist by socket credentials is
planned in [Per-principal ZFS dataset scoping](#per-principal-zfs-dataset-scoping).

### Request paths are confined to a daemon-owned per-user root

An authorised identity is not enough: the paths a request names decide _where_ root creates, changes owners and modes, unlinks and mounts. Every path the daemon acts on for a caller therefore lies under a directory the daemon owns, and the daemon acts on it through descriptors, never by a path it resolves again later (`crates/ah-fs-snapshots-daemon/src/containment.rs`). Before 2026-12, `MountAgentHarborFsFuse { mount_point: /etc }` had root `create_dir_all` and chown `/etc` to the caller, following symlinks, and an interpose socket hint of `/etc/shadow` had root unlink `/etc/shadow` and chown and chmod `/etc` to `0770`: one request from any peer was local root.

**Layout.** Each uid has a **per-user root**, `<base>/<uid>/`:

```text
<base>/                  the daemon's, writable by no group or other
  <uid>/                 the per-user root: made by the daemon, its own, 0755
    fuse-runtime/        reserved: the daemon's FUSE runtime files for this uid
    <anything else>      the caller's subtree: mount points, runtime directories, sockets
```

- `<base>` is `/run/agentharborfsd-users` for a root daemon on Linux and `/var/run/agentharborfsd-users` (that is, `/private/var/run`) on macOS, where the sealed system volume has no `/run` to make. The base is a sibling of the daemon's socket directory (`/run/agentharborfsd`, `0750` to the access group), never inside it, like the clone root `/run/agentharborfsd-clones`: a sandbox given the socket's directory sees no per-user root, and a user who may not enter the socket's directory still reaches its own paths. A root daemon makes its base `0711` (passed through, listed by nobody). An unprivileged daemon uses `$XDG_RUNTIME_DIR/agentharborfsd-users`, else `/run/user/<uid>/agentharborfsd-users` on Linux and `/tmp/ahfsd-<uid>` on macOS. The macOS base is short because a client's interpose socket, `<base>/<uid>/interpose-sessions/<pid>-<n>-<8 hex>/agentharborfs.sock`, must fit macOS's 104-byte `sun_path`, and `$TMPDIR/agentharborfsd` did not. A non-root daemon makes its base `0700`, and tightens an existing one of its own to `0700`. It refuses a base that belongs to another user, is a symlink, or is writable by a group or other. In the shared `/tmp`, another user who makes `/tmp/ahfsd-<uid>` first can only deny the daemon its mounts, never redirect them. `AGENTHARBORFSD_USER_ROOT` overrides the base (tests, development daemons). A base that is not the daemon's, or that a group or other may write, is refused, and so is a per-user root that is not the daemon's.
- Every directory above the one handed to the caller is the daemon's and writable by no group or other, made `0755` by the daemon when missing, so the caller can rename or replace nothing on the way to its own directory. Only the last directory (a mount point, a runtime directory, the directory of a socket) becomes the caller's. A path below any directory that is not the daemon's (another uid's, or one already handed to the caller) is refused, and nothing of another uid is changed. Every such directory must also be on the per-user root's filesystem. The walk refuses to cross a mount (`RESOLVE_NO_XDEV` on Linux, and an `st_dev` comparison with the per-user root on every platform). A directory that is a mount point is refused even when it reports the daemon's uid and mode `0755`. Those values come from whoever serves that filesystem: a caller's own FUSE server, mounted with `allow_root` on a mount point the daemon handed it, could report them and then answer a name below it with a symlink to `/etc`. A caller's own directory that is already a mount point is refused just before the daemon would chown it and start the host on it. Nothing is given away or mounted over on a caller's mount.
- The names the daemon keeps for itself in a per-user root (today `fuse-runtime`) are reserved: a path whose first component below the per-user root is one of them, in any ASCII case, is refused, so a caller can never have a directory of its own made inside the daemon's runtime directory.

**What is confined.**

- `MountAgentHarborFsFuse`: `mount_point`, made `0755` and given to the caller before each start of the host.
- `MountAgentHarborFsInterpose`: the runtime directory (default `<per-user root>/interpose`) and the socket (default `agentharborfs.sock` in it); the directory is given to the caller `0770`.
- `MountAgentHarborFsInterposeWithHints`: as above, with the `runtime_dir` and `socket_path` hints. A socket directly in the per-user root is refused (it lives in a directory of the caller's). A stale entry at the socket path is removed only when it is not a directory and is the caller's or the daemon's. A daemon that runs as the requester makes the socket as the requester's, and the supervisor leaves it alone. Otherwise, the supervisor gives the socket to the requester only when it is a socket with a single link that belongs to the requester or the daemon. It checks this before and after the change, and acts through an `O_PATH` descriptor on Linux. A caller who owns the directory could otherwise hard-link another socket in at that name, a root-owned one included where nothing like `fs.protected_hardlinks` prevents it, and have root give that socket away.

The FUSE runtime directory (the host's config, mount point record, status, PID and log files, and a RamDisk backstore's tmpfs) is the daemon's own: `<per-user root>/fuse-runtime` for a requester other than the daemon's user, unless `AGENTHARBORFS_FUSE_RUNTIME_DIR` names one. The RamDisk tmpfs inside it is mounted owned by the requester and private to it (the `mode=0700`, `uid=` and `gid=` mount options), never given away by a later change of owner by path: the per-user roots are passed through by every local user, and a tmpfs root's default mode is `1777`. It is opened without following a symlink, kept only when it belongs to the daemon (`0755`), and every file in it is written through an `O_NOFOLLOW` descriptor and checked to be a regular file with one link. A `HostFs` backstore root is not made by the daemon. The host opens its store and makes what is missing with the rights it runs with. On Linux that is the requester's, because a root daemon drops the host's privileges to the requester. Where the host keeps the daemon's identity (macOS, whose macFUSE host keeps root), a `HostFs` or `Overlay` backstore is refused for every requester but root ("a HostFs or Overlay backstore needs a host that runs as the requester"); such a host would also read an overlay's lower root as root, past the permissions of the directories above it. Such a host would open the store, its lock file and its database as root by path, and would follow symlinks the requester planted in a directory of its own.

**How a path is resolved and acted on.** A path must be absolute, hold no `.` or `..` component, and lie strictly below the per-user root; this lexical check runs in the request dispatcher, before the handler, so a refused request creates nothing, changes no owner or mode, and unlinks nothing. Each component is then resolved from the per-user root's descriptor with `openat2(2)` and `RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS` on Linux 5.6 and later, and one component at a time with `O_NOFOLLOW` elsewhere, so a symlink anywhere in the path, or an escape from the root, is refused. Directories are made with `mkdirat(2)`, ownership and modes are set with `fchown(2)`/`fchmod(2)` on the opened directory, and a stale socket is removed with `unlinkat(2)` only after `fstatat(AT_SYMLINK_NOFOLLOW)` shows what it is.

Before the supervisor unmounts a FUSE mount point by path (`fusermount -u`, `umount`), it walks the directories above the mount point again with the same checks. If they are no longer the daemon's, or no longer on the per-user root's filesystem, nothing is unmounted by path, and the failure is reported in the mount's status.

**Refusals.** A refused path is answered with an `Error` that names the request, what the path was (for example `FUSE mount point`, `interpose socket path`), the path and the per-user root, and says why: outside the root or holding `.`/`..`, a symlink or non-directory component, a component of another uid, a group- or other-writable directory above it, or a directory the daemon keeps for itself. For example: `MountAgentHarborFsFuse refused: FUSE mount point /etc refused: it must be an absolute path strictly under the per-user root /run/agentharborfsd/1000 (no '.' or '..' components)`.

**Btrfs subvolumes.** The Btrfs requests name paths in the Btrfs allowlist instead, refused with a `..` component and otherwise canonicalized and checked against it by the dispatcher, and every one needs the peer's credentials: a request whose peer could not be read is refused (it used to count as root's).

- `CloneBtrfs`/`SnapshotBtrfs`: the source and the destination's directory are opened with no symlink anywhere in their paths; the source must be the caller's (or the caller root), and the destination's directory root's or the caller's. A root daemon creates the snapshot with the `BTRFS_IOC_SNAP_CREATE_V2` ioctl on the directory's descriptor, naming the leaf and passing the source's descriptor, after checking on that descriptor that the source is the root of a btrfs subvolume (older kernels would otherwise snapshot the subvolume that holds a plain directory); an entry already at the name, a symlink included, fails with `EEXIST`. A non-root daemon runs `btrfs subvolume snapshot` with its own rights on the `/proc/<daemon pid>/fd/<n>` paths of those descriptors. The clone is reached again through the directory's descriptor and given to the caller by a descriptor walk that changes symlinks as links and never leaves the clone's device (it used to be `chown -R <path>`).
- `DeleteBtrfs`: the subvolume is opened with no symlink in its path, its owner checked on that descriptor (the caller's, or the caller root), and the descriptor kept open while the delete runs. The subvolume's id is read through the descriptor's `/proc/<daemon pid>/fd/<n>` path (`btrfs inspect-internal rootid`) and the subvolume is deleted by that id (`btrfs subvolume delete --subvolid`), so a caller who may write the parent cannot rename another user's subvolume into the checked name between the check and the delete. The delete never recurses (no `-R`): the kernel refuses a subvolume that still holds nested subvolumes, which may be other users'.

**The interpose daemon.** A root supervisor runs `agentharborfs-daemon` as the requester, with the requester's gid as its only group (`setgroups([gid])`, no supplementary groups read from the user database, so a group the requester dropped is not handed back) and no capabilities: it never acts as root on the paths of a session. The Linux FUSE host is dropped the same way, keeping only `CAP_SYS_ADMIN`. A `snapshot.export` is served only on a connection bound to the snapshot's branch scope, materialised in a staging directory only that daemon can enter, handed over by a descriptor walk that never follows the export's symlinks, and renamed into the requester's own `0700` directory `<export root>/<uid>/` under an export root the daemon owns (`0711`).

Clients learn the root with `ResolveUserRoot` (below) and place their paths
beneath it: an on-demand FUSE mount at
`<root>/agentharborfs[-<worktree>]-<workspace hash>`, an interpose session at
`<root>/interpose-sessions/<session>/agentharborfs.sock`. A path an operator
names explicitly (`AGENTHARBORFS_FUSE_MOUNT_POINT`, the interpose `_HINT`
variables, `ah-fs-snapshots-daemonctl --mount-point/--socket-path/--runtime-dir`)
is sent verbatim and refused unless it lies beneath the root.

### Owned ZFS resources belong to the uid that created them

The AH labels on a ZFS resource (`ah:owner`, `ah:branch`, `ah:lease-id`, `ah:lease-expires`, `ah:lifecycle`) are readable by every local user with `zfs get`, so a request that repeats them proves nothing about who sent it. The daemon therefore records the uid each resource was created for and compares it with the peer's kernel uid (`SO_PEERCRED` on Linux, `getpeereid(2)` on macOS):

- **Recording.** Every dataset, snapshot and clone the daemon creates for `CreateZfsOwned`, `SnapshotZfsOwned` or `CloneZfsOwned` carries the user property `ah:owner-uid=<peer uid>`, passed with `-o` to the allocating `zfs create`, `zfs snapshot` or `zfs clone` together with the other AH properties, so no crash leaves a resource without it.
- **Checking.** A request acts on an existing AH resource only when that resource's `ah:owner-uid` is set locally on it (source `local`) and equals the peer's uid, or the peer is root (uid 0). This covers adopting a resource on replay (`CreateZfsOwned`, `SnapshotZfsOwned`, `CloneZfsOwned`), snapshotting an AH dataset, cloning from an AH snapshot, unmounting and destroying (`DeleteZfsOwned`, `UnmountZfsOwned`, `DeleteZfsExact`, `UnmountZfsExact`), renewing a lease (`RenewZfsLease`), and preparing a clone teardown (`PrepareZfsCloneTeardownExact`, which also requires it of each snapshot it deletes and of the clone it promotes). The check runs before any `zfs` command that changes, mounts or chowns anything, and a refusal is an `Error` naming the resource and the uid it belongs to.
- **No recorded uid.** A value inherited from a parent dataset does not count: it says nothing about who created the resource. An AH resource with no locally set `ah:owner-uid`, such as one created before the daemon recorded it, is acted on only for root, except as the next rule allows; the refusal names the resource and the missing property.
- **Resources made before the uid was recorded.** A non-root peer may still act on an AH resource with a locally set `ah:lifecycle` but no locally set `ah:owner-uid` in two cases: a filesystem that is not a clone (`origin` is `-`) and none of whose snapshots has a dependent clone (a clone promoted before the uid was recorded shows up that way), is mounted, and whose mounted root is owned by the peer's uid (the root must open with no symlink in its path, lie on a different device than its parent, and be ZFS on Linux); or a snapshot whose dataset has the peer's uid set locally. Legacy clones stay root's. The daemon records `ah:owner-uid` only after the request's identity check passes, and before it acts.
- **No peer.** A request whose peer credentials could not be read is refused: there is no uid to record or to compare.
- **Plain datasets.** A dataset or snapshot with no AH property at all, neither set nor inherited, such as the repository dataset a workspace snapshot is taken of, is not an AH resource. Snapshotting it, and cloning from a snapshot of it, are governed by the dataset allowlist alone.
- `ConfirmZfsAbsentExact` changes nothing and is not restricted.

When `CreateZfsOwned` gives a dataset's mounted root to the peer, it opens the mountpoint with no symlink in any component of its path (`openat2` with `RESOLVE_NO_SYMLINKS`, or an `O_NOFOLLOW` walk where `openat2` is unavailable) and chowns it by descriptor, so a symlink in a parent directory cannot redirect the root daemon's `fchown`.

### Elevation is armed only by the daemon's own user or root

`RegisterDecisionToken` arms a single-use elevation and `RunElevated` redeems it. The child of `RunElevated` runs outside any sandbox, in the daemon's namespaces, so the identity rule above is not enough: it lets every peer name its own uid, and a sandboxed agent holds the daemon socket as its user. Both requests are therefore served only to a peer whose kernel-reported uid is **0** or **the daemon's own effective uid**. Any other peer, and a peer whose credentials could not be read, gets `<request> refused: only root or the daemon's own user may arm or run an elevation`, and nothing is registered or spawned. For a root daemon this means root only; a daemon running as a user (development, tests) also serves that user, so an agent sandboxed as that user can still reach it, and such a daemon must not be carried into a sandbox.

A registered token records the uid of the peer that registered it, and `RunElevated` redeems it only if that uid is root or the daemon's own user.

The elevated child inherits nothing from the request that could steer it:

- **Environment**: exactly `PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`; `HOME`, `USER`, `LOGNAME` and `SHELL` from the password database entry of the target uid (only `HOME=/` when it has none); and the request's `TERM` when it is a plain terminal type (at most 64 letters, digits, `.`, `_`, `+` or `-`). The request's other `env` entries are discarded.
- **Working directory**: the request's `workdir` (empty means `/`), only when it is absolute, holds no `.` or `..` component and is reached with no symlink in any component; the daemon opens it that way and the child enters it by descriptor (`fchdir`), so the path is not resolved again. Any other `workdir` is refused, before the token is spent; on macOS that includes paths through `/tmp`, `/var` and `/etc`, which are symlinks to `/private/...` (name the `/private` path).
- **`argv[0]`**: the program, or the request's `AH_RUN_ELEVATED_ARG0` override when its file name is the program's file name (`ls` or `./ls` for `/usr/bin/ls`). Any other override is refused, since a multi-call binary chooses what it runs by that name and the token authorizes the program.

A broker that runs as an ordinary user therefore cannot use a root daemon to run commands and must use its `sudo -n` backend (`Sudo-Broker.md` § "Privileged execution & the terminal illusion"). The broker does not yet choose that backend by itself when a root daemon's socket is present: `issues/2026-12-10-the-sudo-brokers-daemon-backend-asks-for-uid-0-which-the-daemon-refuses-so-approved-commands-fail-where-a-daemon-runs.org`. Tests: `crates/ah-fs-snapshots-daemon/tests/elevation_authority.rs`.

---

## Wire protocol

### Encoding

Requests and responses are SSZ‑encoded (Ethereum Serialization), then hex‑encoded, one message per line:

```
client → server:  hex_encode(ssz_encode(Request)) \n
server → client:  hex_encode(ssz_encode(Response)) \n
```

File descriptors (for PTY forwarding) are passed out‑of‑band via `SCM_RIGHTS` ancillary data on the Unix socket.

The daemon serves requests concurrently and spawns children for some of them, so a descriptor received for one request must never reach a child spawned for another. Every descriptor the daemon receives is close-on-exec from the moment it exists in the daemon: on Linux it is received with `MSG_CMSG_CLOEXEC`; on other systems (macOS has no such flag) `FD_CLOEXEC` is set on it immediately after `recvmsg`. Copies the daemon makes for a child's stdio are made with `F_DUPFD_CLOEXEC`, and a PTY pair the daemon allocates is marked close-on-exec; the child's stdio is installed on 0, 1 and 2 with `dup2`, which clears the flag there.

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
| `ResolveUserRoot`                      | Name (and make) the caller's per-user root     | Linux/macOS |

`ResolveUserRoot` carries the identity (`uid`, `gid`) the client will name in
its mount requests; the daemon authorizes it like a mount request (a non-root
peer may name only itself, a peer without credentials is refused), makes
`<base>/<uid>` when missing (daemon-owned, 0755) and answers `SuccessWithPath`
with it. It is the last selector of the `Request` union, so every earlier
selector keeps its byte. A daemon that predates it cannot decode the request and
closes the connection unanswered; a client takes that as "no per-user roots"
and names the paths it named before containment, which such a daemon serves.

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

- **ZFS**: `zfs list`, `zfs snapshot`, `zfs clone`, `zfs destroy -r`, `zfs set mountpoint=`, `zfs mount`, `zfs unmount`, and `zfs set ah:owner-uid=<uid>` on a legacy AH resource once it has been adopted for the peer.
- **Btrfs**: `btrfs subvolume snapshot`, `btrfs inspect-internal rootid` and `btrfs subvolume delete --subvolid` (never `-R`), `btrfs subvolume show`, each given `/proc/<daemon pid>/fd/<n>` paths of descriptors the daemon opened and checked ([Btrfs subvolumes](#request-paths-are-confined-to-a-daemon-owned-per-user-root)).
- **General**: a clone's mount point is daemon-owned, under the ZFS mount root `/tmp/ah-zfs-clones`, and set by `zfs clone -o mountpoint=`; `CreateZfsOwned` keeps the dataset's inherited mountpoint, which is not checked against that root. The daemon gives the peer a mounted root only after checking it (the dataset reports `mounted=yes`, the path has no symlink in any component, and the directory is a mount root), with `fchown(2)` on that descriptor; a Btrfs clone is given to it by a descriptor walk that never follows a symlink; AgentHarborFS mount points and runtime directories are made and given to it by descriptor under its per-user root ([Request paths are confined to a daemon-owned per-user root](#request-paths-are-confined-to-a-daemon-owned-per-user-root)). Nothing runs `mkdir -p` or `chown -R` on a path a request names.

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

Whatever the mode, the workload holds only its stdio after `execve`. Every child the daemon spawns, whether a request workload (the sandboxed workload, a `RunElevated` child), a supervised transport (the FUSE host, the interpose daemon) or a helper tool (`hdiutil`, `mount`, `zfs`, the launcher probe and the like), marks every descriptor from 3 up close-on-exec in the forked child before `execve`: `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)` on Linux; otherwise `fcntl` with `FD_CLOEXEC` on each descriptor number below the open-file limit, capped at 65536. The step runs after stdio is installed and, for a workload, before the chroot and privilege drop. Together with received descriptors being close-on-exec from the start, no descriptor the daemon holds for one request reaches a child spawned for another (SEC-720). Only in dev mode (a `dev` build with `AH_DEV_MODE` set) does the daemon start a process without this step: `git rev-parse --show-toplevel`, to find the worktree root its paths derive from. It settles that root before it reads its first request, while it holds no descriptor a client sent, and no request makes it look the root up again (SEC-720). No descriptor above 2 is passed to a child on purpose; one that ever is must be named explicitly and have close-on-exec cleared after this step.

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

- **Path traversal**: AgentHarborFS mount points, runtime directories and sockets are confined to the caller's per-user root and resolved without following symlinks ([Request paths are confined to a daemon-owned per-user root](#request-paths-are-confined-to-a-daemon-owned-per-user-root)); ZFS mount points must canonicalize to a path under a ZFS mount root with no `..`; Btrfs paths are canonicalized, checked against the Btrfs allowlist, and then opened with no symlink in them. The remaining gap is the `LaunchAgentHarborFsSandbox` chroot path, which is validated as an existing directory but not canonicalized.
- **UTF‑8 handling**: `String::from_utf8_lossy()` is used, which silently replaces invalid bytes rather than rejecting malformed input.
- **No length limits**: Path strings have no explicit bounds checking beyond what the OS enforces.

### Recommendations

1. **Socket permissions** — Restrict to a dedicated group in production (`0o770` with `agentharborfs` group). Requested identities are already authorised against the peer credentials ([Requested identities are authorised against the peer](#requested-identities-are-authorised-against-the-peer)).
2. **Path canonicalization** — Confine the `LaunchAgentHarborFsSandbox` chroot path the way the mount paths are confined: reject `..` components and symlinks, and act on it through a descriptor.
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
rules after it, unchanged: destructive and lease requests act only on resources
whose locally set `ah:owner` and `ah:lifecycle` match (and, for the exact
requests, `ah:branch` and `ah:lease-id`), and whose locally set `ah:owner-uid`
is the principal's uid unless the principal is root
([Owned ZFS resources belong to the uid that created them](#owned-zfs-resources-belong-to-the-uid-that-created-them)).
`ah:owner` names the deployment and `ah:owner-uid` the principal, so two
principals that share an entry cannot tear down each other's owned resources
in it, and principals with disjoint scopes cannot reach each other's resources
at all.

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
