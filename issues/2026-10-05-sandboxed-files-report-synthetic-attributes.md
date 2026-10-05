# Sandboxed files report synthetic attributes, not the object's

|             |                                                                                                            |
| ----------- | ---------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                       |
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
