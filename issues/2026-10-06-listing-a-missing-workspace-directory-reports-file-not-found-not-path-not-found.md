# Listing a missing workspace directory reports `ERROR_FILE_NOT_FOUND`, where the host reports `ERROR_PATH_NOT_FOUND`

|             |                                                                                                      |
| ----------- | ---------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                 |
| Recorded    | 2026-10-06                                                                                           |
| Observed in | agent-harbor @ b079d924c (`agents`); the one-off below with the `FsCore::rmdir` emptiness fix on top |
| Area        | Windows interpose shim, `FindFirstFileW` on a workspace path                                         |

## Observed

`FindFirstFileW("<dir>\*")` where `<dir>` does not exist fails with
`ERROR_FILE_NOT_FOUND` (2) in the session and `ERROR_PATH_NOT_FOUND` (3) on the
host, whether the directory never existed or was removed in the session.
`drive_alias_probe list` (one `FindFirstFileW` on `<dir>\*`), interpose
transport (§ 5.8 map on), on identical host and workspace trees:

| `<dir>`                                     | Host    | Sandbox |
| ------------------------------------------- | ------- | ------- |
| `rd\never` (never existed)                  | `ERR:3` | `ERR:2` |
| `rd\two` (emptied, then `RemoveDirectoryW`) | `ERR:3` | `ERR:2` |
| `rd\emptied` (exists, empty)                | `OK`    | `OK`    |

The WinFsp transport answered `ERR:2` for the removed directories as well
(`e2e_windows_sandbox_a_workspace_directory_is_removed_only_when_empty`, run on
b079d924c, cells `LS_TWO` and `LS_MIXED_AFTER`, before those cells were dropped
from the test). The cause is not investigated: the two codes are told apart
by whether the _directory_ part of the pattern resolves, and the shim's
answer looks like the error of a lookup of the pattern's final component.

Programs branch on the difference — "the directory is not there" versus "it
has no matching entries" — so the code is not cosmetic.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: the APIs that report on an operation
answer as they would outside the sandbox. On the host, `FindFirstFileW` fails
`ERROR_PATH_NOT_FOUND` when the directory in `lpFileName` does not exist
(<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfilew>;
`STATUS_OBJECT_PATH_NOT_FOUND` from the open of the directory).

## Evidence

A one-off session (b079d924c with the `FsCore::rmdir` emptiness fix, which does not touch listing) on a fixture tree (`rd\never` absent, `rd\two\one.txt`,
`rd\emptied\x.txt`):

```
drive_alias_probe list LS_NEVER <ws>\rd\never          -> host ERR:3, sandbox ERR:2
drive_alias_probe delete D <ws>\rd\two\one.txt; rmdir RM <ws>\rd\two
drive_alias_probe list LS_REMOVED <ws>\rd\two          -> host ERR:3, sandbox ERR:2
drive_alias_probe delete DX <ws>\rd\emptied\x.txt
drive_alias_probe list LS_EMPTIED <ws>\rd\emptied      -> host OK,    sandbox OK
```

run as `ah sandbox --fs-snapshots agentharborfs-interpose -- bash -c …` and
directly on a host copy.

## Related

- `issues/2026-10-06-removing-a-workspace-directory-does-not-check-that-it-is-empty.md`
  (where it was noticed).
