# On a ReFS host a workspace object's 128-bit file ID is its 64-bit index zero-extended, not the host's ID

|             |                                                                                                                                           |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                      |
| Recorded    | 2026-10-06                                                                                                                                |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                                                                       |
| Area        | `agentharborfs-interpose-shim` (`windows/file_identity.rs`), `agentharborfs-core` (`ObjectIdentity`, `FsCore::object_identity_in_branch`) |

## Observed

An unmodified workspace file on `D:`, a ReFS Dev Drive (`fsutil fsinfo
volumeinfo D:` → `File System Name : ReFS`), read with
`GetFileInformationByHandle` and `GetFileInformationByHandleEx(FileIdInfo)`:

| Class                                       | Host                                                | Sandbox (interpose, map on, and WinFsp alike)             |
| ------------------------------------------- | --------------------------------------------------- | --------------------------------------------------------- |
| 64-bit index (`GetFileInformationByHandle`) | `8e1fb368:6000000002b8a306`                         | `8e1fb368:6000000002b8a306`                               |
| `FILE_ID_INFO` (serial:128-bit id)          | `108e1fd68e1fb368:0000000000b8a3060000000000000002` | `108e1fd68e1fb368:`**`00000000000000006000000002b8a306`** |

(128-bit ids printed most significant byte first.) The host's 128-bit id is
not its 64-bit index zero-extended; the sandbox reports the zero-extension,
so the same file has one 128-bit id outside the session and another inside.
A host junction opened as itself shows the same
(`0000000000b8a3370000000000000000` on the host,
`00000000000000006000000000b8a337` in the session). Inside the session the
classes agree with each other, as 435b25d27 / aab70be62 intended; what
differs is the host's answer. On the WinFsp volume `FileIdInfo` fails
`ERROR_INVALID_PARAMETER` for objects the adapter serves (§ 5.8), a separate,
documented limitation not measured here.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary "the APIs that
report on them answer as they would there"; § 5.8 "File identity": an
unmodified workspace file "reports its host object's index". § 5.8 currently
also _describes_ this behaviour — "on a ReFS host, whose 128-bit identifiers
are not a zero-extended index, a workspace object's 128-bit identity is not
the host's (the overlay keeps the host's 64-bit index only)" — as a
consequence of what the overlay stores, not as a decision with a reason or a
recorded cost; nothing there makes it a requirement. Programs that use the
128-bit form on ReFS (where the 64-bit index is not guaranteed unique,
<https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info>)
see a different file from the one the host showed them — e.g. CPython ≥ 3.12
takes `os.stat().st_ino` from `FILE_ID_INFO` (inferred from its
documentation, not measured here).

## Evidence

A C probe (MinGW-w64 UCRT gcc 16.1) printing `GetFileInformationByHandle`
and `FILE_ID_INFO` for a handle, run on the host and with
`ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `--fs-snapshots agentharborfs-winfsp`
under `cmd.exe /c`, on a fresh git workspace on `D:`, every binary built from
ec3e088bb. Interpose run, then the host on the same workspace after it:

```
H_INFO=8e1fb368:6000000002b8a306
H_ID128=108e1fd68e1fb368:00000000000000006000000002b8a306
HOST_INFO=8e1fb368:6000000002b8a306
HOST_ID128=108e1fd68e1fb368:0000000000b8a3060000000000000002
```

WinFsp run (another workspace): sandbox `00000000000000006000000002b8a3ec`,
host `0000000000b8a3ec0000000000000002`.

## Suggested direction

Pin the host's 128-bit id beside the 64-bit index wherever the overlay pins
the host identity (`register_lower_copyup_node`, the lower listing's
`LowerFs::identities_in`) and report it in `FileIdInformation` and the
`FileIdExtd*` listings; keep zero-extension for branch nodes (no host id
exists). The trade-off is 8 more bytes per pinned node and per listed entry
on the wire. If this is instead accepted as a limitation, § 5.8 should say so
as a decision with its cost, not only as a description.

## Related

- aab70be62 (a workspace listing and handle report the object's identity),
  which noted this.
