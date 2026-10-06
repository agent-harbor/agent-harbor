# A link opened as itself is reported as a plain object once its handle is passed to another process

|             |                                                                                                              |
| ----------- | ------------------------------------------------------------------------------------------------------------ |
| Status      | open                                                                                                         |
| Recorded    | 2026-10-06                                                                                                   |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                                          |
| Area        | `agentharborfs-interpose-shim` (`windows/passed_handles.rs`), `agentharborfs-proto` (`PassedHandleIdentity`) |

## Observed

`lnk` is a junction to `tdir` in the host workspace, made before the session.
A sandboxed process opens it as itself (`FILE_FLAG_OPEN_REPARSE_POINT |
FILE_FLAG_BACKUP_SEMANTICS`, inheritable) and passes the handle to a child
two ways; `FileAttributeTagInfo` on the handle (attributes:reparse tag):

| Holder of the handle                     | Host           | Interpose (map on) | WinFsp         |
| ---------------------------------------- | -------------- | ------------------ | -------------- |
| the opener                               | `410:a0000003` | `410:a0000003`     | `410:a0000003` |
| a child that inherited it                | `410:a0000003` | **`10:0`**         | **`10:0`**     |
| a suspended child it was duplicated into | `410:a0000003` | **`10:0`**         | **`10:0`**     |

`0x410` is `FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY`,
`0xa0000003` `IO_REPARSE_TAG_MOUNT_POINT`. The receivers see a plain
directory. The identity, which 435b25d27 made travel with the handle, does
arrive (`LH_INHERIT_INFO` and `LH_DUP_INFO` both equal the owner's
`8e1fb368:6000000000b8a337`, the host junction's).

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: a link in the workspace — made in the
session or already there — is reported as the host reports it, and the APIs
"answer as they would there". On the host a handle is a handle on one object
in every process that holds it: `FileAttributeTagInfo` on the junction opened
with `FILE_FLAG_OPEN_REPARSE_POINT` answers `FILE_ATTRIBUTE_REPARSE_POINT |
FILE_ATTRIBUTE_DIRECTORY` and `IO_REPARSE_TAG_MOUNT_POINT` in the owner, an
inheriting child and a child it was duplicated into alike (measured above).
§ 5.8 "File identity" states the same for identity: a passed handle "reports
in the receiver the identity its owner reads, in every one of these classes".

## Evidence

A ~250-line C probe (MinGW-w64 UCRT gcc 16.1), run on the host and with
`ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `--fs-snapshots agentharborfs-winfsp`
under `cmd.exe /c`, on a fresh git workspace on `D:`, every binary built from
ec3e088bb. `probe linkhand LH <ws>\lnk` opens the link inheritable with
`FILE_FLAG_OPEN_REPARSE_POINT`, prints its tag info, runs itself as
`probe handle LH_INHERIT <value>` with `bInheritHandles=TRUE`, then creates
`probe handle LH_DUP -` suspended, `DuplicateHandle`s the handle into it and
writes the value to its stdin. Interpose run:

```
LH_OWNER_TAG=410:a0000003
LH_INHERIT_INFO=8e1fb368:6000000000b8a337
LH_INHERIT_TAG=10:0
LH_DUP_TAG=10:0
```

Cause (from the code): a handle on a link node is a handle on an empty
backstore placeholder; the owner's shim reports it as the link from
`FdState::reparse_tag` (recorded from `FdOpenWindowsResponse::reparse_tag`).
A passed handle carries `PassedHandleIdentity` — the object's `file_index`
and the handle's own kernel identity — but not the reparse tag, and
`adopt_passed_handle()` sets only `file_index` on the receiver's entry, so
the receiver's handle-query hooks see `reparse_tag == 0` and the kernel's
answer for the placeholder goes out.

## Suggested direction

Carry the reparse tag in the announcement (a field appended to
`PassedHandleIdentity`, as 435b25d27 appended the identity) and set it on
adoption. The trade-off is one more wire field per announcement; the
alternative — the receiver asking the daemon for the path's link state on
adoption — costs a round-trip per adopted handle and can disagree with what
the owner opened if the link changed since.

## Related

- 435b25d27 (passed handles report their owner's identity), which noted this.
- `e2e_windows_sandbox_a_passed_handle_reports_its_owners_identity` covers
  files only.
