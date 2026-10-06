# Sandboxed files report synthetic attributes, not the object's

|             |                                                                                                            |
| ----------- | ---------------------------------------------------------------------------------------------------------- |
| Status      | in-progress (fix on the `attrs-fix` branch of agent-harbor)                                                |
| Recorded    | 2026-10-05                                                                                                 |
| Observed in | agent-harbor @ 9f1dbaff9 (`agents`)                                                                        |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs`, `crates/agentharborfs-interpose-shim/src/windows/links.rs` |

## Observed

Inside a Windows sandbox, `GetFileAttributesW` reports a fixed attribute set
per class, never the object's own `FILE_ATTRIBUTE_*` bits:

- a **passthrough object** served by the WinFsp adapter (carve-out, read-only
  passthrough) reports `FILE_ATTRIBUTE_ARCHIVE` (`0x20`) for every file
  (`object_attributes`, used by `passthrough_file_info` and
  `get_security_by_name`), whatever the host file has;
- a **workspace object** opened through the interpose shim reports
  `FILE_ATTRIBUTE_NORMAL` (`0x80`) for every file
  (`links::file_attributes_for`, `links::listing_attributes`).

Measured by `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`
(probe `drive_alias_probe replace`, which prints `<key>_ATTRS`), interpose
(§ 5.8 map on) and WinFsp transports alike, for files the fixture created
with these attributes on the host and then replaced:

| File                                             | Host (`GetFileAttributesW`) | Carve-out | Workspace |
| ------------------------------------------------ | --------------------------- | --------- | --------- |
| plain, replaced                                  | `0x20`                      | `0x20`    | `0x80`    |
| not-content-indexed, `CREATE_ALWAYS` + temporary | `0x2120`                    | `0x20`    | `0x80`    |
| not-content-indexed, superseded + temporary      | `0x120`                     | `0x20`    | `0x80`    |
| hidden, replaced naming it hidden                | `0x22`                      | `0x20`    | `0x80`    |

The host-side carve-out file itself does carry the right attributes (the
adapter writes them on the host); only what the sandbox reports is wrong.

A consequence measured in the workspace: a hidden file is replaced by
`CREATE_ALWAYS` with `FILE_ATTRIBUTE_NORMAL`, which the host refuses with
`ERROR_ACCESS_DENIED` (`CreateFileW`: "fails … if the file exists and has the
`FILE_ATTRIBUTE_HIDDEN` or `FILE_ATTRIBUTE_SYSTEM` attribute") — the
workspace copy has no hidden attribute to protect it. Read-only host files
(`FILE_ATTRIBUTE_READONLY`) are likewise reported writable; whether a write
then fails depends on which layer opens the host file.

### Re-measured on b079d924c (`agents`, 2026-10-06), every read and set route

`drive_alias_probe` gained `attrs` (every route a program reads an object's
attributes by: `GetFileAttributesW`, `GetFileAttributesExW`,
`FindFirstFileW`, a `FileIdBothDirectoryInfo` listing of the parent,
`GetFileInformationByHandle` and `FileBasicInfo` on a handle), `setattrs`
(`SetFileAttributesW`, `SetFileInformationByHandle(FileBasicInfo)`) and
`semantics` (a write open, a read open, a delete-on-close set on a handle,
`DeleteFileW`, a file added to a directory). The new
`e2e_windows_sandbox_files_report_and_keep_their_attributes` runs them in a
workspace, a `--mount-rw` carve-out and a read-only directory against the
same calls on an identical host directory: **610 violations** (305 per
transport, interpose with the map on and WinFsp alike), and the extended
`e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host` (which now
compares the `_ATTRS` it printed) **36**. What the sandbox reports, against
the host:

| Object (host attributes)       | Carve-out / read-only dir, every route | Workspace path query, listing | Workspace handle |
| ------------------------------ | -------------------------------------- | ----------------------------- | ---------------- |
| plain file (`0x20`)            | `0x20`                                 | `0x80`                        | `0x20`           |
| read-only (`0x21`)             | `0x20`                                 | `0x80`                        | `0x20`           |
| hidden (`0x22`)                | `0x20`                                 | `0x80`                        | `0x20`           |
| system (`0x24`)                | `0x20`                                 | `0x80`                        | `0x20`           |
| not-content-indexed (`0x2020`) | `0x20`                                 | `0x80`                        | `0x20`           |
| hidden directory (`0x12`)      | `0x10`                                 | `0x10`                        | `0x10`           |
| read-only directory (`0x11`)   | `0x10`                                 | `0x10`                        | `0x10`           |

The workspace handle is on the object's backstore copy, which the copy-up
created without the object's attributes (a clone is created
`FILE_ATTRIBUTE_NORMAL`); the path queries and listings are the shim's
synthetic `FILE_ATTRIBUTE_NORMAL` / `FILE_ATTRIBUTE_DIRECTORY`.

Setting them:

- **Carve-out:** `SetFileAttributesW` and `FILE_BASIC_INFO` succeed and
  change nothing — the adapter's `SetBasicInfo` is a no-op for a passthrough
  object (the host file keeps `0x20`; times are not set either).
- **Workspace:** `SetFileAttributesW` succeeds and changes nothing a Windows
  query reports (the shim's hook sends a POSIX `chmod`); `FILE_BASIC_INFO`
  reaches the backstore copy, so a handle then reports `0x2004` while the
  path and the listing still report `0x80`.
- **Read-only directory:** every set is refused (`ERROR_ACCESS_DENIED`), as
  required.

What the attributes decide:

- **A read-only carve-out file is deleted on the host.** A delete-on-close
  (`FileDispositionInfo`) succeeds and the file is gone after the session,
  where the host refuses it (`ERROR_ACCESS_DENIED`); a write open of a file
  made read-only in the session succeeds. WinFsp's own read-only checks
  see the `FILE_ATTRIBUTE_ARCHIVE` `GetSecurityByName` reports.
- **A read-only workspace file** opens for writing, and a delete-on-close
  deletes it (`DeleteFileW` then fails `ERROR_FILE_NOT_FOUND`), where the
  host refuses both with `ERROR_ACCESS_DENIED`; so does one made read-only
  with `SetFileAttributesW` in the session.
- **A hidden workspace file** is replaced by `CREATE_ALWAYS` without naming
  it hidden (`OK`), where the host refuses it (`ERROR_ACCESS_DENIED`).
- **Read-only directories** behave as on the host in every class: a write
  open and a file added inside succeed (NTFS does not honour the attribute on
  a directory).

Evidence: `just test-rust-package-focused ah-cli --test
sandbox_workspace_agentharborfs_windows
e2e_windows_sandbox_files_report_and_keep_their_attributes
e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host --no-capture`
on b079d924c with the new probe and test (the violation lists name every
route and object).

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2: isolation without
refusal — a program sees a file as it is on the host. A passthrough object
is "the real host object" (§ 5.2 row 3 / 4) and should report the host's
attributes; a workspace object should report the attributes its copy has
(and keep those it was created or replaced with).

## Evidence

`just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host --no-capture`:
the `_ATTRS` lines of its diagnostic dump. The test prints these values and
does not compare them, citing this file.

## Suggested direction

The adapter has the host attributes in hand (`HostObject::attributes`,
`HostDirEntry::attributes`) and could report them for passthrough objects,
including in listings; `FILE_ATTRIBUTE_READONLY` then makes WinFsp refuse a
write open, as NTFS does. The workspace needs the daemon to store and report
attributes per node (`SetBasicInfo`, `Create`, `Overwrite` already receive
them). Both change what every sandboxed program sees, so they need the
transparency suite rerun.

## Related

- `issues/2026-10-05-replacing-a-workspace-file-reports-a-new-file.md`
- WinFsp `Overwrite` (replace or merge attributes):
  <https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>
