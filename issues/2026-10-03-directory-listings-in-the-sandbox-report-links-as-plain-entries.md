# Directory listings in the Windows sandbox report a link as a plain entry

<!-- cspell:ignore junc symdir symfile tdir reparsepoint DATAW LISTFIND LISTNT -->

|             |                                                                                                                                                                                                                                       |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3                                                                                                                                       |
| Recorded    | 2026-10-03                                                                                                                                                                                                                            |
| Observed in | agent-harbor @ fd684f836 (`agents`; the relevant code is unchanged at 30ccf95a3)                                                                                                                                                      |
| Area        | the Windows interpose shim's enumeration hooks (`write_find_data` in `windows/hooks.rs`, `write_one_entry` and `nt_query_directory_via_daemon` in `windows/nt_hooks.rs`); `DirEntry` in `agentharborfs-proto`; `FsCore::readdir_plus` |

## Observed

Links created in the workspace are link nodes in the branch (M2) and report
themselves as links to `GetFileAttributesW` and `FSCTL_GET_REPARSE_POINT`, but
a directory listing of the workspace describes each of them as a plain entry.
Measured with the same probe on the host and in `ah agent sandbox` (identical
on `agentharborfs-interpose` with the § 5.8 device map on and off and on
`agentharborfs-winfsp`):

| Entry                | Host (both routes)                      | `FindFirstFileW`          | `NtQueryDirectoryFile`    |
| -------------------- | --------------------------------------- | ------------------------- | ------------------------- |
| junction `l_junc_ws` | `dir=true reparse=true tag=mount-point` | `dir=false reparse=false` | `dir=true reparse=false`  |
| dir symlink          | `dir=true reparse=true tag=symlink`     | `dir=false reparse=false` | `dir=true reparse=false`  |
| file symlink         | `dir=false reparse=true tag=symlink`    | `dir=false reparse=false` | `dir=false reparse=false` |

(`dir` is `FILE_ATTRIBUTE_DIRECTORY`, `reparse` is
`FILE_ATTRIBUTE_REPARSE_POINT`, `tag` is `WIN32_FIND_DATAW::dwReserved0` /
`FILE_ID_BOTH_DIR_INFO::EaSize`.)

Two causes, measured and read in the code:

- `FindFirstFileW` is answered from the daemon's `DirEntry`, whose `kind` says
  only "symlink" (2) — not which link — and `write_find_data` maps anything that
  is not a directory (1) to `FILE_ATTRIBUTE_NORMAL`, with `dwReserved0 = 0`.
- `NtQueryDirectoryFile` on a directory opened with `CreateFileW` +
  `FILE_FLAG_BACKUP_SEMANTICS` (the route of
  `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`) never reaches the
  daemon: `fd_open_via_daemon` registers every `CreateFileW` handle as
  `HandleKind::File`, and `nt_query_directory_via_daemon` serves only
  `HandleKind::Directory`, so the kernel lists the **backstore** copy of the
  directory — where a link is the empty placeholder an `O_NOFOLLOW` open left
  (`dir=true` for a directory link, but no reparse attribute). An entry that
  exists only in the lower layer and was never opened in the session is
  missing from that listing (`untouched.txt`: host `listed`, sandbox `missing`),
  so this route does not show the session's merged view at all.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 (Transparency): "the APIs that report on
them answer as they would there." NTFS lists a link with
`FILE_ATTRIBUTE_REPARSE_POINT`, and `FindFirstFileW` / `NtQueryDirectoryFile`
carry its reparse tag in `dwReserved0` / `EaSize`
(<https://learn.microsoft.com/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>,
<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_both_dir_information>).
A listing in the workspace is the session's merged view (§ 5.2, "Workspace").

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs` (cells `*_LISTFIND`,
`*_LISTNT`, `WS_UNTOUCHED_*`), run by

```sh
just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows \
  --no-capture e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host
```

with the M3 probe on the fd684f836 product code: every `*_LISTFIND` and
`*_LISTNT` cell differs from the host as in the table.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M2
  notes ("directory enumeration still lists a link as a plain entry") and M3.
- `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 5.11.
