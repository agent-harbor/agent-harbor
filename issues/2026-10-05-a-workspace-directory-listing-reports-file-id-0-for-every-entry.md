# A workspace directory listing reports file ID 0 for every entry

|             |                                                                                   |
| ----------- | --------------------------------------------------------------------------------- |
| Status      | open                                                                              |
| Recorded    | 2026-10-05                                                                        |
| Observed in | agent-harbor @ 838b6c5ef (`agents`)                                               |
| Area        | `crates/agentharborfs-interpose-shim/src/windows/nt_hooks.rs` (directory listing) |

## Observed

Inside the sandbox, on both transports (interpose with the § 5.8 map on, and
WinFsp — workspace opens go through the interpose shim on both), a workspace
directory listed with `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`
(`NtQueryDirectoryFile(FileIdBothDirectoryInformation)`) reports `FileId` 0
for every entry. The shim builds the listing from the daemon's `DirRead`
entries (`PendingDirEntry`: name, directory flag, length, link kind), which
carry no identity. A handle on the same entry reports the backstore copy's
file index:

```
WS_A_ONE_LISTED: host=OK:6000000002b5690d sandbox=OK:0000000000000000
WS_A_ONE_INFO:   host=OK:8e1fb368:6000000002b5690d sandbox=OK:8e1fb368:6000000002b56953
```

So every entry of a workspace directory has the same listing identity, and it
is never the identity a handle on the entry reports. MSYS2/Cygwin take
`readdir`'s `d_ino` from this field on a file system they consider to have
good inode numbers — which, since the 2026-10-05 change, the redirected drive
reports itself to be (the host's NTFS/ReFS name).

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: the APIs that report on an object
answer as they would on the host, where a listing's `FileId` is the entry's
file index. Not specified further: an entry not yet opened has no backstore
copy, so the identity the listing should report for it — the lower object's,
or the copy's the first open will make — is a design decision (§ 5.8 "File
identity" describes what the WinFsp adapter does: a copied-up node keeps the
lower object's index).

## Evidence

`e2e_windows_sandbox_file_identity_is_the_objects`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`) prints the
`WS_*_LISTED` values and does not require them, pointing here.

## Related

- `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object.md` (the
  same defect in the WinFsp adapter's own listings).
