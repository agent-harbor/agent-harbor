# A delete marked through one open completes, or is lost, while another open holds the object

|             |                                                                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                    |
| Recorded    | 2026-10-07                                                                                                                                              |
| Observed in | agent-harbor @ 918608689 (`agents`)                                                                                                                     |
| Area        | `agentharborfs-interpose-shim` (`complete_last_close`, `deferred_unlink_via_daemon`); the daemon's shared opens (`agentharborfs-daemon` `shared_opens`) |

## Observed

A sandboxed process opens a workspace file or empty directory twice — an
ordinary open first (the "keeper"), then a second open — marks it for
deletion through the second open and closes that open, keeping the first.
It then reads the name while the keeper holds the object, and closes the
keeper:

| Read while the keeper holds it (`drive_alias_probe delete-pending`)     | Host              | Interpose (map on) and WinFsp, alike |
| ----------------------------------------------------------------------- | ----------------- | ------------------------------------ |
| file, `FILE_FLAG_DELETE_ON_CLOSE` open closed: `GetFileAttributesW`     | `ERR:5`           | **`ERR:2`**                          |
| … `NtQueryAttributesFile`                                               | `ERR:0xc0000056`  | **`ERR:0xc0000034`**                 |
| … `CreateFileW` `OPEN_ALWAYS`                                           | `ERR:5`           | **`OK`** (a new file)                |
| … `DeleteFileW`                                                         | `ERR:5`           | **`OK`**                             |
| directory, the same: `GetFileAttributesW` / `IN_CREATE`                 | `ERR:5` / `ERR:5` | **`ERR:2`** / **`OK`**               |
| file, delete disposition set and that open closed: `GetFileAttributesW` | `ERR:5`           | **`OK`**                             |
| … `CreateFileW` `CREATE_NEW`                                            | `ERR:5`           | **`ERR:80`**                         |
| … `DeleteFileW`                                                         | `ERR:5`           | **`ERR:1117`**                       |
| directory, the same: `GetFileAttributesW` / `CreateFileW`               | `ERR:5` / `ERR:5` | **`OK`** / **`ERR:1117`**            |
| directory, the same, once the keeper is closed too (`AFTER`)            | `ERR:2`           | **present**                          |

(keys `DP_{F,D}_ON_CLOSE_OTHER_OPEN_*` and `DP_{F,D}_DISP_OTHER_OPEN_*`; the
file's `DISP_OTHER_OPEN_AFTER` reads present too, but a replacing rename made
before it had put another file at the name.)

So a delete-on-close open removes the name at its own last close, though
the object is still open; and a delete disposition set through one open is
lost when another open of the object is held at that open's close: the name
stays, ordinary, after the keeper is closed too — on the host it goes.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 ("A delete pending reads as one
by name"): NTFS keeps the delete of a file, not of an open — the object goes
when its last handle of any open is closed, and until then every open of it
fails `STATUS_DELETE_PENDING`; a `FILE_FLAG_DELETE_ON_CLOSE` open makes it
delete-pending at its own last close, and the object goes when the other
opens close too
(<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>,
<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>;
measured on the host above).

## Evidence

`drive_alias_probe delete-pending DP <dir>`, cases `ON_CLOSE_OTHER_OPEN` and
`DISP_OTHER_OPEN`, on the host and under `ah sandbox --fs-snapshots
agentharborfs-interpose` (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and
`agentharborfs-winfsp`, as
`e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host`
runs it (it leaves these two cases out of its comparison for this reason).

Cause (from the code; inferred, not traced): the shim counts the handles of
one open (`FdState`), and a shared open the holds of that open's handles; a
second open of the same object is a separate `FdState`, which nothing ties to
the first. At the marking open's last close the session's `Remove` runs:
for a delete-on-close open (the daemon opened the backstore copy without the
flag) it removes the name; for a disposition, which the shim also passed to
the kernel on the backstore copy, the copy is delete-pending in the kernel
while the keeper holds it, the removal fails, and nothing retries it.

## Suggested direction

Tie a pending delete to the object rather than to the open: either track
every open of an object that has a delete pending (one daemon round trip per
open and close of such an object only), or keep a delete whose marking open
closed while the backstore copy is still held (the kernel still has it,
delete-pending) as pending in the daemon, answer by-name requests for it
`STATUS_DELETE_PENDING`, and complete the overlay's delete once the kernel
has deleted the copy (checked before serving a request while such a delete
is pending). Trade-off: the first costs round trips on hot paths; the
second relies on the copy being the one object every open of the name is on.

## Related

- `issues/2026-10-07-a-delete-pending-workspace-object-reads-as-present.md`,
  whose measurement found it.
