# Renaming a workspace directory or file leaves it at its old name, and a renamed directory arrives empty

|             |                                                                                                                                                                                                                               |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | in-progress (fix on `agents`, with `issues/2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target.md`)                                                                                                   |
| Recorded    | 2026-10-07                                                                                                                                                                                                                    |
| Observed in | agent-harbor @ edbb6283a (`agents`)                                                                                                                                                                                           |
| Area        | `agentharborfs-core` (`FsCore::rename`, `FsCore::rename_in_branch`, `move_child_atomically`; whiteouts — `Branch::whiteouts`); their callers: the interpose daemons' `Rename`/`Renameat`, the WinFsp, FUSE and FSKit adapters |

## Observed

A rename in the branch of an object only the lower layer (the host
workspace) has moves an empty copy of it. The source is copied up as a bare
node (`ensure_overlay_copy_up` → `copy_up_from_lower`, which makes a
directory node with no entries) and that node is moved, but:

- **no whiteout is recorded for the old name**, so the lower object comes
  back there — listed, opened, read, and in the way of a `mkdir` there;
- **a directory's lower entries stay behind**: the moved node lists at its
  new name only what the branch itself had made in it, and the lower layer
  is read at the new name, where the host has nothing;
- **a file arrives without its bytes** in an interpose session: the copy-up
  puts them in the core's storage, not at the backstore path the
  interposed open serves.

edbb6283a's `AgentHarborFS.md` text ("has whited the name out — deleted the
file, removed the directory or the link, renamed it away") describes what
should happen; nothing records the rename.

Core level, on `origin/agents` @ edbb6283a (a temporary `agentharborfs-core`
probe, `just test-rust-package-focused agentharborfs-core probe_ --no-capture`;
lower `old/{a.txt, sub/b.txt}`, `src/s.txt`, `dst/d.txt`, `tfile.txt`):

| Step                                                   | Interpose session (host paths)                         | Plain overlay (`/` paths) | Branch-explicit (`rename_in_branch`) |
| ------------------------------------------------------ | ------------------------------------------------------ | ------------------------- | ------------------------------------ |
| rename `old` → `moved`                                 | `Ok(())`                                               | `Ok(())`                  | `Ok(())` (after `mkdir_in_branch`)   |
| `stat` `old`, `old/a.txt`                              | `Ok`, `Ok`                                             | `Ok`, `Ok`                | `Ok`, `Ok`                           |
| open `old/a.txt`                                       | `Ok(created=Some(false))`                              | —                         | —                                    |
| list root                                              | both `moved` and `old`                                 | both                      | both                                 |
| list `moved`; `stat` `moved/a.txt`                     | `[]`; `NotFound`                                       | `[]`                      | `[]`                                 |
| `mkdir` `old`                                          | `Err(AlreadyExists)`                                   | `Err(AlreadyExists)`      | —                                    |
| remove `dst` (file, then itself), rename `src` → `dst` | `Ok(())`; list `dst` `[]`; `stat` `src` `Ok`           | same                      | —                                    |
| rename the file `tfile.txt` → `t2.txt`                 | `Ok(())`; `stat` `tfile.txt` `Ok`; `t2.txt` reads `""` | —                         | —                                    |

End to end, `e2e_windows_sandbox_a_name_taken_from_the_workspace_is_a_new_object`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, added
with the fix; binaries built from edbb6283a plus the test) runs the same
`drive_alias_probe` calls (`MoveFileExW(…, 0)`, `FindFirstFileW`, `ReadFile`,
`CreateDirectoryW`, `RemoveDirectoryW`, `DeleteFileW`) and MSYS2 `mv`/`ls`/
`mkdir`/`cat` on a host copy and in `ah sandbox`. 33 cells differ from the
host on each transport — the same 33 on `agentharborfs-interpose` (§ 5.8 map
on) and `agentharborfs-winfsp`; the rename cells among them:

| Key                                 | Call                                                     | Host                     | Sandbox (both)        |
| ----------------------------------- | -------------------------------------------------------- | ------------------------ | --------------------- |
| `R_LS_OLD`                          | list `old` after `MoveFileExW(old, moved)`               | `ERR:3`                  | `OK:a.txt,sub`        |
| `R_RD_OLD`                          | read `old\a.txt`                                         | `ERR:3`                  | `OK:A`                |
| `R_LS_MOVED`                        | list `moved`                                             | `OK:a.txt,sub`           | `OK` (empty)          |
| `R_RD_MOVED`                        | read `moved\a.txt`                                       | `OK:A`                   | `ERR:2`               |
| `R_LS_MOVED_SUB` / `R_RD_MOVED_SUB` | `moved\sub`, `moved\sub\b.txt`                           | `OK:b.txt` / `OK:B`      | `ERR:3` / `ERR:3`     |
| `R_MK`                              | `CreateDirectoryW(old)`                                  | `OK`                     | `ERR:183`             |
| `R_RM`                              | `RemoveDirectoryW(old)`                                  | `OK`                     | `ERR:145`             |
| `O_LS` / `O_RD`                     | `dst` after `src` was renamed onto the removed `dst`     | `OK:s.txt` / `OK:S`      | `OK` / `ERR:2`        |
| `O_LS_SRC`                          | list `src`                                               | `ERR:3`                  | `OK:s.txt`            |
| `F_RD_OLD` / `F_RD_NEW`             | read `f.txt` / `g.txt` after `MoveFileExW(f.txt, g.txt)` | `ERR:2` / `OK:F`         | `OK:F` / `ERR:2`      |
| `C_LS_TWICE2`                       | list `twice2` after `MoveFileExW(twice, twice2)`         | `OK:o.txt`               | `OK`                  |
| `C_MK`                              | `CreateDirectoryW(twice)`                                | `OK`                     | `ERR:183`             |
| `MSYS_LS_M2` / `MSYS_LS_M2_D`       | `mv m1 m2; ls -A m2; ls -A m2/d`                         | `d x.txt` / `y.txt`      | empty / empty         |
| `MSYS_LS_M1` / `MSYS_MKDIR`         | `ls m1`, `mkdir m1` after the `mv`                       | `2` / `0`                | `0` / `1`             |
| `LIST_RD`                           | the listing of `rd` at the end                           | no `old`, `src`, `f.txt` | all three still there |

The host workspace is unchanged afterwards on both transports (the test
checks it).

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: renaming a file or directory in the
workspace is "a change in the branch (overlay), never in the host workspace",
with the semantics it has outside the sandbox — `MoveFileExW` and `rename(2)`
move the object: its old name is gone, its new name holds it and everything
in it (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html>).
`AgentHarborFS.md` § "Copy-up Triggers & Whiteouts" lists a rename among the
ways the branch whites a lower name out. overlayfs either refuses such a
directory rename with `EXDEV` (so `mv` copies it) or records a redirect
(<https://docs.kernel.org/filesystems/overlayfs.html#renaming-directories>);
it never leaves the source in place or the destination empty. The core code
is shared, so the plain-overlay column holds for the FUSE (Linux) and FSKit
(macOS) adapters' `rename` as well — inferred from the core-level
measurement; not measured on those hosts.

## Evidence

The probe and the end-to-end test above. The e2e run's per-cell table and
captures: `D:\ah-temp\f115348a\run-3455130\ah-cli-agentharborfs-a_name_taken_from_the_workspace_is_a_new_object-*.log`
on the measuring host.

## Suggested direction

Whiteout the source of every rename whose old name the lower layer still
shows. Before a directory moves, make what its view still reads from the
lower layer objects of the branch (a deep copy-up, a clone where the
backstore can make one), and make the moved directory opaque at its new
name, so nothing the host has there merges into it. A redirect (overlayfs's
`redirect_dir`) would avoid the copy at rename time but make every lower
read below the new name follow it.

## Related

- `issues/2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target.md`
  — a directory made over a taken name must be opaque; the same fix.
- edbb6283a (a removed workspace object stays removed for every open).
