# A write-capable open of an overlay-cache file only the host has loses its content or fails

|             |                                                                                        |
| ----------- | -------------------------------------------------------------------------------------- |
| Status      | open                                                                                   |
| Recorded    | 2026-10-06                                                                             |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                    |
| Area        | `FsCore::fd_open_windows_resolve_target` (overlay-backed cache arm), Windows interpose |

## Observed

A file of an `--overlay` cache that only the host has, opened for reading and
writing (`GENERIC_READ | GENERIC_WRITE`) without truncation, is either served on
an EMPTY session copy that reports it was created, or the open fails with an I/O
error. `drive_alias_probe open` (each open followed by a read of the file),
both transports (interpose with the § 5.8 map on, and WinFsp) alike:

| Open of `HOST` (holds `HOST`)          | Host                     | Sandbox                        |
| -------------------------------------- | ------------------------ | ------------------------------ |
| `OPEN_ALWAYS`                          | `OK:183`, content `HOST` | `OK:0`, content empty          |
| `FILE_OPEN_IF`                         | `OK:1`, content `HOST`   | `OK:2` (`FILE_CREATED`), empty |
| `OPEN_EXISTING`                        | `OK:0`                   | `ERR:1359`                     |
| `FILE_OPEN`                            | `OK:1`                   | `ERR:0xc00000e5`               |
| `TRUNCATE_EXISTING`                    | `OK:0`, content empty    | `ERR:1359`, content `HOST`     |
| `FILE_OVERWRITE`                       | `OK:3`, content empty    | `ERR:0xc00000e5`               |
| `CREATE_ALWAYS`                        | `OK:183`                 | `OK:0`                         |
| `FILE_SUPERSEDE` / `FILE_OVERWRITE_IF` | `OK:0` / `OK:3`          | `OK:2` / `OK:2`                |

A missing file is not found as on the host either: `OPEN_EXISTING`,
`TRUNCATE_EXISTING` and a plain read fail `ERR:1359` (host `ERR:2`), `FILE_OPEN`
and `FILE_OVERWRITE` `0xc00000e5` (host `0xc0000034`). The host cache itself
was left unchanged in every case.

Cause, from reading the code: the resolver's `PathCategory::OverlayBackedCache`
arm returns, for any write intent, the session path under the backstore
without copying the host file there (its comment leaves "seeding the upper with
host content on first write" to the WinFsp adapter, which is not on this path)
and returns `created: None`. The daemon (`windows_fd_open`) then opens that
missing path itself: `OPEN_ALWAYS` creates it empty and reports it created,
`OPEN_EXISTING` / `TRUNCATE_EXISTING` fail, and the failure is reported as
`EIO`. For a read, the resolver returns the host path even when the file is
missing, and the daemon's failed open is again `EIO`.

## Expected

`Local-Sandboxing-on-Windows.md` § 5.2 row 2 (and § 1 "Important cache design
point"): an overlay-backed cache reads "existing host data at same path;
writes copy-up into session upper". § 1.2: within the boundary an operation
has the semantics it has outside the sandbox and the APIs report it as there —
an open that does not truncate keeps the file's content, an overwriting one
empties it, `CREATE_ALWAYS` / `OPEN_ALWAYS` of an existing file leave
`ERROR_ALREADY_EXISTS`, `NtCreateFile` reports `FILE_OPENED` /
`FILE_OVERWRITTEN` / `FILE_SUPERSEDED`
(<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>,
<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>),
and an open of a missing file fails `ERROR_FILE_NOT_FOUND` /
`STATUS_OBJECT_NAME_NOT_FOUND`.

## Evidence

`e2e_windows_sandbox_an_overlay_cache_open_behaves_as_on_the_host`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe
`drive_alias_probe open` with the `READ` pseudo-disposition), run on
ec3e088bb with the test added: 29 violations per transport (58 in all),
together with the exclusive-create ones of
`issues/2026-10-06-an-exclusive-create-in-an-overlay-cache-is-opened-as-open-existing.md`.

```
just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows \
  e2e_windows_sandbox_an_overlay_cache_open
```

## Related

- `issues/2026-10-06-an-exclusive-create-in-an-overlay-cache-is-opened-as-open-existing.md`
- `Local-Sandboxing-on-Windows.md` § 1.2 "What an open reports it did"
