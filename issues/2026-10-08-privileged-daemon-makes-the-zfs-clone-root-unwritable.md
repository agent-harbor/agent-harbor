# The privileged daemon makes the shared ZFS clone root unwritable for everyone else

<!-- `drwxr` is not a word: it is the mode column of the verbatim `ls -ld`
     output quoted below, so it is ignored here rather than added to the
     shared dictionary. -->
<!-- cspell:ignore drwxr -->

|             |                                                             |
| ----------- | ----------------------------------------------------------- |
| Status      | open                                                        |
| Recorded    | 2026-10-08                                                  |
| Observed in | agent-harbor `93040f96f` (`agents-to-dev-2026-10-02`)       |
| Area        | fs-snapshots daemon, ZFS clone mounts, unprivileged callers |

## Observed

`/tmp/ah-zfs-clones` is the ZFS clone mount root
(`crates/ah-fs-snapshots-daemon/src/operations.rs:36`,
`crates/ah-fs-snapshots/src/zfs.rs:1313`). The **privileged** daemon creates it
on its first clone mount, with `std::fs::create_dir_all(&mountpoint)`
(`operations.rs:1771`) under root's umask, so it lands root-owned and `0755`:

```
$ ls -ld /tmp/ah-zfs-clones
drwxr-xr-x 2 root root 2 Oct  2 18:37 /tmp/ah-zfs-clones
```

`/tmp` is sticky and world-writable, so _creating_ the root is available to
anyone — but once root has created it, no unprivileged process can create
anything **inside** it. The first privileged clone mount on a host therefore
takes the shared root away from every unprivileged consumer, permanently, until
somebody deletes the directory by hand. One mount is enough; no leak is needed.

## Expected

A path shared between a privileged daemon and unprivileged clients is usable by
both, or it is not shared. Which of those is intended is the decision here.

**Not decided by any spec.** The ZFS and fs-snapshots specifications describe
clone lifecycle and the daemon's privileged operations, not the ownership or
mode of the mount root. **Proposed**, one of:

- the daemon creates the root `1777` (sticky, like `/tmp`) so unprivileged
  callers can add their own subdirectories without being able to remove each
  other's; or
- the root is **not** shared: privileged mounts go somewhere only the daemon
  uses, and unprivileged callers get a per-user root under
  `$XDG_RUNTIME_DIR` or the user cache. This is the stronger option — a
  world-writable mount root shared across users is itself a hazard.

The second is probably right, but it changes a path that may be recorded in
durable rows (`branch_workspaces.exec_path` stores strings like
`/tmp/ah-zfs-clones/clone/repo`), so it needs a migration story rather than a
one-line change.

## Reproduction

On a host where the privileged fs-snapshots daemon has mounted at least one
clone, as an unprivileged user:

```sh
mkdir /tmp/ah-zfs-clones/$USER-probe   # EACCES
```

## Investigation

Found while fixing `e2e_native_tui_consent_real_agent_cursor`, which failed in
0.020 s because it tried to build its work root under this path. That test only
needed _an_ isolation-pattern path and now builds one in its own `TempDir`
(`9633e2eac`), so the test is green — but the product hazard is untouched and
would bite any other unprivileged consumer of that root the same way.

Note the daemon's own test configuration already sidesteps this: `zfs_mount_root`
is `#[cfg(test)]`-switched to a per-pid directory under the platform temp dir
(`operations.rs:30-37`), so no test exercises the shared-root case.
