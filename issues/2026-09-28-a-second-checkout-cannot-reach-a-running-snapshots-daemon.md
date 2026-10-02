# A command run from a second checkout cannot reach a running snapshots daemon, and demands sudo instead

|             |                                                                           |
| ----------- | ------------------------------------------------------------------------- |
| Status      | open                                                                      |
| Recorded    | 2026-09-28                                                                |
| Observed in | agent-harbor @ 80cfc7fcde                                                 |
| Area        | `crates/ah-domain-types/src/workspace.rs` — daemon socket path resolution |

## Observed

With a privileged daemon already running and serving the exact dataset required,
`ah review --working-copy cow-overlay --fs-snapshots zfs` run from a _second_ checkout
of the same repository failed:

```
Error: Failed to prepare branch workspace
Caused by:
    sudo authentication is required to start the filesystem snapshots daemon, but this
    command is not attached to an interactive stdin. Start it first with
    `just start-ah-fs-snapshots-daemon`, configure passwordless sudo for the development
    daemon, or install and enable the ah-fs-snapshots-daemon system service
```

The daemon was running, as root, with `--allowed-zfs-dataset rpool/AH_test_zfs/test_dataset`
— the dataset the second checkout lives on. The command could not see it because the
socket path is derived from the _workspace_ identity: the running daemon listened on
`/run/user/1000/agentharborfsd/agent-harbor-ab4a74fc/…`, keyed to the first checkout,
while the command computed a different `{dirname}-{hash}` and found nothing there.

The advice in the message cannot resolve it either: starting a second daemon needs the
sudo the message is complaining about, and the system service cannot serve cow-overlay at
all (sibling issue). What does work is undocumented — setting
`AH_FS_SNAPSHOTS_DAEMON_SOCKET` to the running daemon's path.

## Expected

The per-workspace socket is deliberate, and the reason is good.
`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode (Worktree Isolation)":

> In production, a single daemon instance handles all workspaces on the machine.
>
> During development, different git worktrees may contain incompatible modifications to
> the daemon. To avoid cross-contamination between test runs, dev mode … isolates each
> worktree's daemon instance by inserting a workspace identifier into socket and mount
> paths

That rationale covers a worktree carrying _modifications to the daemon_. It does not
cover the ordinary case observed here: a second checkout at the **same commit**, wanting
the daemon that is already running and already authorised for its dataset. For that
case the isolation has no cross-contamination to prevent, and its cost is a hard
failure whose stated remedies do not apply.

**Where the specification is incomplete.** The section states the isolation and its
motive but says nothing about how a caller reaches an existing daemon when isolation is
not wanted, and `AH_FS_SNAPSHOTS_DAEMON_SOCKET` — the mechanism that actually works — is
documented only in a doc comment in `workspace.rs`. **Proposed**: the section documents
the override as the supported way to share a daemon across checkouts, and the
autostart failure names it, since it is the one remedy that works without privilege.

## Evidence

```sh
pgrep -af 'bin/ah-fs-snapshots-daemon'
#  … --socket-path /run/user/1000/agentharborfsd/agent-harbor-ab4a74fc/ah-fs-snapshots-daemon
#    --allowed-zfs-dataset rpool/AH_test_zfs/test_dataset   (running as root)

# From /rpool/AH_test_zfs/test_dataset/agent-harbor: autostart + sudo demand, as above.
# With AH_FS_SNAPSHOTS_DAEMON_SOCKET set to that path: the run proceeded and produced
# two live ZFS clones.
```

## Suggested direction (optional)

Before concluding that a daemon must be started, look for a running one that is
authorised for the dataset in question — or, less ambitiously, name the override in the
failure message. The present message lists three remedies, two of which need privilege
and one of which cannot work for cow-overlay, while omitting the one that needs neither.

## Related

- `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode (Worktree Isolation)"
- `issues/2026-09-27-system-daemon-cannot-serve-zfs-cow-overlay.md`
