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
