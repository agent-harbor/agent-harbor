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

### Confirmed on 9f1dbaff9 (`agents`, after the adapter's identity fix)

The adapter fix (9f1dbaff9) made every passthrough object report the host's
identity; the workspace is unchanged, on both transports. Measured with an
extended `drive_alias_probe identity` (adds `_LISTED128`, the 128-bit `FileId`
of `FileIdExtdDirectoryInformation`) on a ReFS `D:` (serial `8e1fb368`), the
fixture's files in `<workspace>\id`, `new.txt` created in the session before
the first read:

```
                  host                                  interpose (map on)                     WinFsp
WS_A_ONE_LISTED   6000000002b617fc                      0000000000000000                       0000000000000000
WS_A_ONE_INFO     8e1fb368:6000000002b617fc             8e1fb368:6000000003b6180a              8e1fb368:6000000003b6182c
WS_A_ONE_ID128    …:0000000000b617fc0000000000000002    …:0000000000b6180a0000000000000003     …:0000000000b6182c0000000000000003
WS_A_ONE_LISTED128                                      ERR:87                                 ERR:87
WS_A_HLA_LISTED   6000000004b617fc (= HLB's)            0000000000000000                       0000000000000000
WS_A_HLA_INFO     8e1fb368:6000000004b617fc             8e1fb368:6000000005b6180a              8e1fb368:6000000005b6182c
WS_A_NEW_LISTED   (none)                                0000000000000000                       0000000000000000
WS_A_NEW_INFO     (none)                                8e1fb368:6000000002b6180a              8e1fb368:6000000002b6182c
```

(The host column of the WinFsp run has its own fixture; its indexes differ
only in the directory part.) So, beyond the listing's 0:

- **An open reports its backstore copy's identity, not the object's.** An
  unmodified workspace file (`ONE`) reports `…3b6180a`, the copy the open
  made, where the host file is `…2b617fc`; `FileIdInfo` is the copy's ReFS
  128-bit identifier. § 5.8's rule for branch objects
  (`FsCore::object_identity_in_branch`: the host object's index for an
  object the branch has not made a new file of, a branch node's otherwise)
  is followed by the WinFsp adapter only; the shim reports neither it nor
  the host's identity.
- **`FileIdExtdDirectoryInformation` (and `FileIdExtdBothDirectoryInformation`)
  fail**: `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` returns
  `ERROR_INVALID_PARAMETER` (87) on a workspace directory — the shim answers
  `STATUS_INVALID_INFO_CLASS` for both extended classes — where the host
  lists them.
- A file created in the branch (`NEW`) reports a backstore index
  indistinguishable from a host object's.

128 violations of the extended `e2e_windows_sandbox_file_identity_is_the_objects`
(64 per transport), all in the workspace; every passthrough check passes.

## Related

- `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object.md` (the
  same defect in the WinFsp adapter's own listings).
