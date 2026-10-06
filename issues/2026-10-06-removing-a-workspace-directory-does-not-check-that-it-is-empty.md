# Removing a workspace directory does not check that it is empty: a non-empty one is removed and its tree vanishes

|             |                                                                                                      |
| ----------- | ---------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                 |
| Recorded    | 2026-10-06                                                                                           |
| Observed in | agent-harbor @ b079d924c (`agents`)                                                                  |
| Area        | `agentharborfs-core` (`FsCore::rmdir`, `FsCore::rmdir_in_branch`) — every transport that removes one |

## Observed

In a session, `RemoveDirectoryW` on a workspace directory that only the
branch's lower layer (the host workspace) has **succeeds even when the
directory is not empty**, and the directory's whole tree disappears from the
session's view. The host refuses the same call with `ERROR_DIR_NOT_EMPTY`
(145). The opposite also happens: a directory whose branch node has no
children of its own is judged empty although the lower layer still shows
entries in it.

Measured on b079d924c with
`e2e_windows_sandbox_a_workspace_directory_is_removed_only_when_empty`
(new, with `drive_alias_probe` `list` / `delete` / `rmdir` /
`rmdir-disposition` subcommands). The host workspace holds `rd\full`
(`a.txt`, `sub\inner.txt`), `rd\two` (`one.txt`, `two.txt`) and `rd\mixed`
(`low.txt`); one sequence of calls runs on an identical host copy and in the
session. Interpose (§ 5.8 map on) and WinFsp answered identically, cell for
cell:

| Step                                                                    | Host                     | Sandbox                   |
| ----------------------------------------------------------------------- | ------------------------ | ------------------------- |
| `RemoveDirectoryW full` (lower-only, two entries)                       | `ERR:145`                | **`OK`**                  |
| `RemoveDirectoryW full\sub`                                             | `ERR:145`                | `ERR:2` — `full` is gone  |
| `full` opened for `DELETE`, `FileDispositionInfo` set                   | `ERR:145`                | `OK`                      |
| … `GetFileAttributesW full` after the close                             | `OK:0x10`                | `ERR:2`                   |
| `FindFirstFileW full\*`, `full\sub\*`                                   | `a.txt,sub`, `inner.txt` | `ERR:2`, `ERR:2`          |
| `DeleteFileW two\one.txt`, then `RemoveDirectoryW two` (`two.txt` left) | `ERR:145`                | **`OK`**                  |
| `DeleteFileW two\two.txt`                                               | `OK`                     | `ERR:2` — gone with `two` |
| `mixed\new.txt` created; `RemoveDirectoryW mixed`                       | `ERR:145`                | `ERR:145`                 |
| `DeleteFileW mixed\new.txt`, `RemoveDirectoryW mixed` (`low.txt` left)  | `ERR:145`                | **`OK`**                  |
| `DeleteFileW mixed\low.txt`                                             | `OK`                     | `ERR:2`                   |
| `FindFirstFileW rd\*` at the end                                        | `full`                   | (empty)                   |

The host workspace was untouched throughout — the loss is of the session's
view, and with it of every file under the directory the agent goes on to
work with.

Cause: `FsCore::rmdir`, finding no branch node for the path, whites the path
out whenever the lower layer has a directory there, without looking inside it;
and for a branch directory node it counts only the node's own children, never
the lower entries the merged listing (`readdir_plus_overlay`) shows beside
them. `FsCore::rmdir_in_branch` (the FUSE, FSKit and WinFsp adapters' entry
point for `/.branches/<id>/…`) has the second half of the same gap, and
neither records a whiteout when it removes a branch node over a lower
directory, so on the plain-overlay configuration the removed directory comes
back from below.

The logic is shared. The Linux and macOS interpose daemons reach the same
`FsCore::rmdir` through `Rmdir`/`Remove`/`Unlinkat`, and so do the FUSE and
FSKit adapters for paths outside a branch directory: there `rmdir(2)` on a
non-empty lower-only directory succeeds where it must fail `ENOTEMPTY`. (Not
measured on a Linux or macOS host; the core-level tests below run the same
calls on every platform, on both the plain-overlay and the interpose
configuration, and fail on b079d924c.)

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the software sees
an ordinary Windows system and operations "succeed with the semantics they
have outside the sandbox"; deleting a directory is "a change in the branch".
`RemoveDirectoryW` removes only an empty directory and fails
`ERROR_DIR_NOT_EMPTY` otherwise
(<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-removedirectoryw>);
POSIX `rmdir(2)` fails `ENOTEMPTY`
(<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rmdir.html>).
`AgentHarborFS.md` § "Copy-up Triggers & Whiteouts" makes deletes whiteouts
that follow POSIX rules. So in the branch, "empty" is the merged view's:
lower entries minus whiteouts, plus entries created in the branch.

## Evidence

- `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` —
  `e2e_windows_sandbox_a_workspace_directory_is_removed_only_when_empty`
  (run on b079d924c's `agentharborfs-core`: 30 violations, the table above).
- `crates/agentharborfs-core/src/tests/overlay_rmdir.rs` — 9 cases (plain
  overlay, `rmdir_in_branch`, interpose session); 7 fail on b079d924c, each
  at the first removal it expects refused.

## Suggested direction

Judge emptiness by the merged view in both `rmdir` and `rmdir_in_branch` — the
branch's children, the lower entries not whited out, and in an interpose
session the backstore entries not whited out — return `DirectoryNotEmpty`
(`ENOTEMPTY`, `ERROR_DIR_NOT_EMPTY`) otherwise, and white out the lower
directory when a branch node over it is removed. A directory _link_ stays
removable whatever its target holds.

## Related

- `issues/2026-10-06-a-delete-disposition-on-a-non-empty-workspace-directory-is-accepted.md`
  — the `FileDispositionInfo` row above: once `rmdir` refuses, the directory
  survives, but the disposition call still reports success.
- b079d924c (lower-layer links), which noted this gap.
