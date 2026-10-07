# On Linux the CLI never finds a machine-wide snapshots daemon, so ZFS hosts silently fall back to Git

|             |                                                                                                                              |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------- |
| Status      | resolved                                                                                                                         |
| Recorded    | 2026-10-07                                                                                                                   |
| Observed in | agent-harbor @ 038405d69 (and the installed 0.6.0 release)                                                                   |
| Area        | `crates/ah-domain-types/src/workspace.rs` — `DaemonPaths::socket_path`; `packaging/systemd/ah-fs-snapshots-daemon.service` |

## Observed

On `gpu-server-001` (NixOS, `/home` on the ZFS dataset `zfs_root/root/home`), both
the installed `ah 0.6.0-dev` and a build of `038405d69` select the Git provider for
a repository under `/home`:

```
$ ah health
Filesystem Snapshot Provider
  [ok] Provider: Git (score: 10)
    Filesystem type: zfs
    [!!] CoW overlay support: no
```

At debug level the ZFS probe explains itself, in a line `ah health` does not show:

```
Daemon request round trip failed ... request="ValidateZfsOwnedProtocol"
  error=Failed to connect to daemon: daemon socket
  "/run/user/1003/agentharborfsd/ah-fs-snapshots-daemon" cannot be inspected:
  No such file or directory (os error 2)
```

The only socket path a production Linux client ever computes is the per-user
`$XDG_RUNTIME_DIR/agentharborfsd/ah-fs-snapshots-daemon` (plus the pre-rename
`agentfsd` path). A daemon installed as a system service cannot be found there:

- the NixOS module in the `agent-harbor/nixpkgs` fork listens on
  `/run/agent-harbor/ah-fs-snapshots-daemon.sock`;
- the packaged unit `packaging/systemd/ah-fs-snapshots-daemon.service` passes no
  `--socket-path`, so the daemon, running as root with no `XDG_RUNTIME_DIR`, binds
  `/run/user/0/agentharborfsd/ah-fs-snapshots-daemon` — a directory no other user can
  reach — and does so under `PrivateTmp=yes`/`ProtectSystem=strict`, whose private
  mount namespace hides every clone it mounts (see
  `2026-09-27-system-daemon-cannot-serve-zfs-cow-overlay.md`).

So on Linux "install and enable the ah-fs-snapshots-daemon system service" — the
remedy the ZFS provider's own note recommends — cannot make ZFS available to anyone.

## Expected

`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode (Worktree
Isolation)" states the production model in its first sentence:

> In production, a single daemon instance handles all workspaces on the machine.

and § "Daemon Architecture and Runtime Paths" describes the daemon as "a privileged
helper process that manages filesystem operations requiring elevated permissions
(ZFS/Btrfs snapshots, FUSE mounts)", required on Linux. A single machine-wide,
privileged daemon needs a machine-wide rendezvous. macOS has one
(`/var/run/agent-harbor/ah-fs-snapshots-daemon`); the Linux path table lists only the
per-user socket, which a root service cannot serve to every user.

**The specification is incomplete here.** It mandates one production daemon per
machine but gives Linux no machine-wide socket, so the code faithfully implements a
per-user-only lookup. **Proposed**: the Linux production socket is
`/run/agentharborfsd/ah-fs-snapshots-daemon` — the per-user
`$XDG_RUNTIME_DIR/agentharborfsd` moved to `/run`. Not `/run/agent-harbor`: the
enrollment daemon owns that directory (`ah-enroll`, removed with its
`RuntimeDirectory` on stop), and a socket under another account's directory fails
the client's trust check.
A production client uses it whenever an entry exists there, and otherwise the
per-user socket a user-started daemon would use; a daemon running as root with no
explicit `--socket-path` binds it. Dev mode keeps its per-worktree isolation.

## Evidence

- `ah health` output above, both binaries, 2026-10-07.
- `ah branch create … --json` at `AH_LOG_LEVEL=debug`: the `ValidateZfsOwnedProtocol`
  transport error above, emitted twice per invocation.
- `systemctl status ah-fs-snapshots-daemon` on the host: "Unit … could not be
  found"; `/run/agent-harbor` absent.

## Related

- `2026-09-27-system-daemon-cannot-serve-zfs-cow-overlay.md` — the mount-namespace half.
- `2026-09-28-a-second-checkout-cannot-reach-a-running-snapshots-daemon.md` — the
  dev-mode per-worktree socket.

## Resolution

Resolved by `eb6ba71e5` (client and daemon resolve `/run/agentharborfsd/ah-fs-snapshots-daemon`
in production; spec amended) and `3ae3bbcda` (socket-activated packaged units). Verified on
gpu-server-001 on 2026-10-07 against the NixOS module from the `agent-harbor/nixpkgs` fork
(`fe29660b8355`): `ah health` reports `Provider: Zfs (score: 90)` on `zfs_root/root/home`, and
`ah branch create --working-copy cow-overlay` produced a mounted ZFS clone through the
system service. Test: `linux_production_socket_prefers_an_installed_system_socket`.
