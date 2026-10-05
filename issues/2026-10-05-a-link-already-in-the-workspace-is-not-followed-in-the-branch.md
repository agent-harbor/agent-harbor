# A link already in the workspace is not followed in the branch: the file behind it is copied up separately

|             |                                                                                    |
| ----------- | ---------------------------------------------------------------------------------- |
| Status      | open                                                                               |
| Recorded    | 2026-10-05                                                                         |
| Observed in | agent-harbor @ 838b6c5ef (`agents`)                                                |
| Area        | `agentharborfs-core` (`FsCore::fd_open_windows_resolve_target`, lower-layer links) |

## Observed

A junction that exists in the host workspace before the session — in the
overlay's lower layer, not created in the branch — is not followed to its
target in the branch. A file opened through it is copied up under the
junction's path, separately from the same file opened through its real
path, and the two copies diverge. With `sub\three.txt` = `THREE` and `linked` a
host junction to `sub` (`mklink /J linked sub`), inside the sandbox:

```
probe write W      <ws>\sub\three.txt  CHANGED   ->  W=OK
probe read  R_SUB  <ws>\sub\three.txt            ->  R_SUB=OK:CHANGED
probe read  R_LINKED <ws>\linked\three.txt           ->  R_LINKED=OK:THREE
```

on the interpose transport (§ 5.8 map on) and the WinFsp transport alike —
workspace opens go through the interpose shim and the daemon on both. The two
paths also report different file identities
(`sub\three.txt` `8e1fb368:6000000002b5597c`, `linked\three.txt`
`8e1fb368:6000000002b5597d`), and listing the junction itself
(`GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` on `<ws>\linked`)
fails `ERROR_IO_DEVICE` (1117), where the host lists `three.txt`.

A junction the session creates in the branch is followed correctly: the same
measurement through it reports the identity of its target.

### Re-measured on 9f1dbaff9 (2026-10-05), both transports

`e2e_windows_sandbox_a_link_already_in_the_workspace_is_followed_in_the_branch`
(new, with a `drive_alias_probe link` subcommand) on a host workspace holding
`hj\sub\three.txt`, `hj\linked` (a junction to `sub`, absolute target), and
— developer mode is on — `hj\dlinked` (a relative directory symbolic link to
`sub`) and `hj\flinked.txt` (a relative file symbolic link to
`sub\three.txt`). Interpose (§ 5.8 map on) and WinFsp answered identically
cell for cell, file indices aside:

| Cell                                                    | Host                                     | Sandbox                                               |
| ------------------------------------------------------- | ---------------------------------------- | ----------------------------------------------------- |
| `linked`: `FindFirstFileW` entry                        | `0x410`, tag `0xa0000003`                | `0x410`, tag `0xa000000c` (a directory symbolic link) |
| `linked`: `FileAttributeTagInfo` on the link itself     | `0x410`, tag `0xa0000003`                | `ERR:1117`                                            |
| `linked`: `FSCTL_GET_REPARSE_POINT`                     | tag `0xa0000003`, `\??\<ws>\hj\sub`      | `ERR:1117`                                            |
| `linked`: `FileIdBothDirectoryInfo` through it          | `three.txt`                              | `ERR:1117`                                            |
| `dlinked`: tag info / reparse data / listing through it | `0x410`/`0xa000000c`, `sub`, `three.txt` | `ERR:1117` each                                       |
| `flinked.txt`: `FileAttributeTagInfo`                   | `0x400`, tag `0xa000000c`                | `0x0`, tag `0x0`                                      |
| `flinked.txt`: `FSCTL_GET_REPARSE_POINT`                | tag `0xa000000c`, `sub\three.txt`        | `ERR:4390` (not a reparse point)                      |

Then, in order: `linked\three.txt` read `THREE`; `sub\three.txt` written
`CHANGED`; `linked\three.txt` read **`THREE`**; `linked\four.txt` written
(`OK`) and `sub\four.txt` read **`ERR:2`**; `dlinked\three.txt` and
`flinked.txt` read **`THREE`**; `flinked.txt` written `VIAFILE` (`OK`) and
`sub\three.txt` read **`CHANGED`**. `GetFileInformationByHandle` gave four
different identities for the one file — interpose: `sub\three.txt`
`8e1fb368:6000000002b62255`, `linked\three.txt` `…2b6224a`,
`dlinked\three.txt` `…2b6225e`, `flinked.txt` `…2b62249`.
`e2e_windows_sandbox_file_identity_is_the_objects`, with the host junction
put back in its workspace fixture, failed with the same divergence (4
violations, `LINKED3` ≠ `SUB3` in both phases on both transports).

Cause: `FsCore::expand_branch_links_counted` follows only the branch's link
nodes and stops at the first name the branch has no node for, leaving the
rest of the path to the host, which follows the lower-layer link to the HOST
target when the object is read; the write's copy-up then registers the path
through the link as a directory and file of its own. The link itself is
reported from `std::fs` metadata (a junction as a directory symbolic link) or
not at all, and an open of it copies it up as if it were a file
(`ERR:1117`). The gap M4 left in the WinFsp adapter is the same cause:
`link_query_in_branch` and `branch_path_crosses_link` consult only link
nodes.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the software sees
an ordinary Windows system, where a path through a junction names its
target. § 1.2's table specifies this for a link created in the workspace
("Following it resolves through the session's own view, and the resolved
target is classified (§ 5.2) like any other path"); a link that was already
there is not mentioned, and following it the same way — through the
session's view of the target, classified there — is the reading that keeps
one file one file. `Windows-Sandbox-Transparency.milestones.org` M4 notes a
related gap left as is ("a link in the lower layer of a branch the adapter
serves … is not reported as a link"), for the adapter only.

## Evidence

Manual run on 838b6c5ef with `drive_alias_probe write`/`read` in
`ah sandbox --fs-snapshots agentharborfs-interpose|agentharborfs-winfsp`, a
fresh git workspace holding `sub\three.txt` and the junction. The identities
and the `ERROR_IO_DEVICE` listing were measured by an earlier revision of
`e2e_windows_sandbox_file_identity_is_the_objects`, whose workspace fixture
now uses a junction made in the branch and points here.

## Related

- `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object.md`.
