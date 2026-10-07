# Opening a removed workspace directory brings it back

|             |                                                                                         |
| ----------- | --------------------------------------------------------------------------------------- |
| Status      | open                                                                                    |
| Recorded    | 2026-10-06                                                                              |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                     |
| Area        | `agentharborfs-core` `FsCore::fd_open_windows_resolve_target` (Windows interpose opens) |

## Observed

The host workspace holds `rd\two\one.txt`. In the session `one.txt` is
deleted and `rd\two` removed (`DeleteFileW`, then `RemoveDirectoryW`, both
`OK`). Every call that _looks up_ `rd\two` afterwards then says it is gone,
but every call that _opens_ it finds it — and an exclusive create says the
name is taken. `drive_alias_probe missing LEAF_REMOVED <ws>\rd\two
<ws>\rd\spare.txt`, interpose transport (§ 5.8 map on) and WinFsp transport
alike, against the same sequence on a host copy:

| Call                                                  | Host         | Sandbox      |
| ----------------------------------------------------- | ------------ | ------------ |
| `GetFileAttributes{,Ex}W`                             | `ERR:2`      | `ERR:2`      |
| `FindFirstFileW(rd\two)`                              | `ERR:2`      | `ERR:2`      |
| `CreateFileW(OPEN_EXISTING)`                          | `ERR:2`      | `OK`         |
| `NtOpenFile` (with and without `FILE_DIRECTORY_FILE`) | `0xc0000034` | `OK`         |
| `NtQueryAttributesFile`                               | `0xc0000034` | `OK`         |
| `RemoveDirectoryW`                                    | `ERR:2`      | `OK`         |
| `CreateFileW(CREATE_NEW)`                             | `OK`         | `ERR:80`     |
| `NtCreateFile(FILE_CREATE)`                           | `OK`         | `0xc0000035` |

So a program that removed a directory can open it again, remove it a second
time, and cannot make a file of that name.

Inferred, not measured: the interposed open resolves a name the branch has no
node for by falling back to the lower layer
(`fd_open_windows_resolve_expanded`, the `lower_fs.stat` arm) without
consulting the branch's whiteouts, so the removed lower directory is found and
copied up again; `register_fd_node` likewise registers a whited-out lower
parent. The stat and listing routes (`getattr`, `readdir_plus`) do consult
them, which is why the look-ups answer correctly.

MSYS2 meets it in ordinary use. Git for Windows' `usr\bin` tools in a
session on each transport (interpose with
`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`, and WinFsp), on a lower-only
`two\{one,two}.txt` and `tree\{x.txt,d\y.txt}`:

```sh
rm two/one.txt two/two.txt
/usr/bin/rmdir two; echo "RC=$?"   # RC=0, as on the host
ls -la .                           # `two` is not listed, as on the host
ls -la two; echo "rc=$?"           # lists `.` and `..`, rc=0 — host: No such file or directory, rc=2
[ -e two ] && echo present         # present — host: nothing
rm -r tree; [ -e tree ] && echo present   # rm exits 0, then: present
```

Measured 2026-10-06 on ec3e088bb's shim and again with the delete-disposition
fix (`issues/2026-10-06-a-delete-disposition-on-a-non-empty-workspace-directory-is-accepted.md`,
closed by that fix, which recorded it); the host workspace is unchanged
throughout.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: a removal in the workspace is a change
in the branch and the software sees an ordinary Windows system — a removed
directory is gone for every call, as it is on the host
([AgentHarborFS.md § Copy-up Triggers & Whiteouts](../specs/AgentHarborFS/AgentHarborFS.md#copy-up-triggers--whiteouts)).

## Evidence

`e2e_windows_sandbox_a_missing_path_is_told_from_a_missing_name`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`) as first
written had this case (`LEAF_REMOVED`, `rd\two` after the setup steps
`SETUP_DEL_ONE` and `SETUP_RM_TWO`); run on ec3e088bb, the cells above are its
output. The case was taken out of that test, which is about missing paths, and
belongs to the fix of this issue.

## Related

- `issues/2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target.md`
  (another whiteout the overlay does not honour on one route).
