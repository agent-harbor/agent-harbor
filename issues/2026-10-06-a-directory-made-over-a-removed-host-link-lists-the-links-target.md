# A directory made where the session removed a host link lists the link target's entries

|             |                                                                                                                           |
| ----------- | ------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                      |
| Recorded    | 2026-10-06                                                                                                                |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                                                       |
| Area        | `agentharborfs-core` (overlay listings: `readdir_plus_overlay*`, `branch_directory_has_entries`; `mkdir` over a whiteout) |

## Observed

The host workspace holds `tdir\inner.txt` and `lnk`, a junction to `tdir`,
made before the session. In the session, `lnk` is removed (the link itself,
as `RemoveDirectoryW` on a junction does), then a directory is made at the
same name. On the host that directory is new and empty. In the branch it
lists the junction target's entries and cannot be removed:

| Step                 | Host | Interpose session (`FsCore::rmdir` / `mkdir` / `readdir_plus`) | Plain overlay (WinFsp/FUSE/FSKit `rmdir` / `mkdir` / `readdir_plus`) |
| -------------------- | ---- | -------------------------------------------------------------- | -------------------------------------------------------------------- |
| remove `lnk`         | `OK` | `Ok(())`; parent lists `[tdir, tfile.txt]`                     | `Ok(())`; root lists `[tdir]`                                        |
| make directory `lnk` | `OK` | `Ok(())`                                                       | `Ok(())`                                                             |
| list `lnk`           | `[]` | `["inner.txt"]`                                                | `["inner.txt"]`                                                      |
| remove `lnk` again   | `OK` | `Err(DirectoryNotEmpty)`                                       | —                                                                    |

The listing reads the lower layer at the path, and the lower path is still
the host junction, which the host follows into `tdir`. The removed link's
whiteout does not survive (or does not mask) the directory made over it, so
nothing marks the new directory opaque, and the emptiness check that
0943c0a7d added (`branch_directory_has_entries`) reads the same merged view
and refuses to remove a directory the session just made empty.

End to end, a C probe under `cmd.exe /c` in `ah sandbox` (binaries built from
ec3e088bb) on a fresh workspace holding `tdir\inner.txt` and `lnk2`, a host
junction to `tdir`: `RemoveDirectoryW(lnk2)` = `OK`,
`GetFileAttributesW(lnk2)` = `ERR:2`, `CreateDirectoryW(lnk2)` = `OK`, then
`FindFirstFileW(lnk2\*)` lists `[inner.txt]` on **both** transports
(`agentharborfs-interpose` with the § 5.8 map on, and `agentharborfs-winfsp`);
the same sequence on the host lists `[]`. The host workspace is unchanged
afterwards (`lnk2` is still its junction).

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: a link that was in the workspace
before the session is followed through the session's own view; removing it
is "a change in the branch", with the semantics it has outside the sandbox —
on the host, a directory made where a junction was removed is a new, empty
directory, and an empty directory is removed. `AgentHarborFS.md`
§ "Copy-up Triggers & Whiteouts": once removed, a lower entry is whited out
"so it does not reappear". The spec does not say how a directory made over a
whiteout treats the lower layer; overlayfs makes it opaque, so nothing below
shows through
(<https://docs.kernel.org/filesystems/overlayfs.html#whiteouts-and-opaque-directories>),
which is the host's answer here.
The same applies to a lower symbolic link to a directory, and to a lower
plain directory removed and recreated (not measured here).

## Evidence

A temporary `agentharborfs-core` test (not committed), run with
`just test-rust-package-focused agentharborfs-core gaps_probe --no-capture`
on ec3e088bb:

```rust
// interpose session (tests::windows_links::Session): ws\tdir\inner.txt
host_junction(&s.ws("lnk"), &s.ws("tdir"));            // mklink /J
s.core.rmdir(&s.pid, &s.ws("lnk"));                   // Ok(())
s.core.mkdir(&s.pid, &s.ws("lnk"), 0o755);             // Ok(())
s.core.readdir_plus(&s.pid, &s.ws("lnk"));             // Ok(["inner.txt"])
s.core.rmdir(&s.pid, &s.ws("lnk"));                   // Err(DirectoryNotEmpty)
// plain overlay (test_core_with_overlay), lower\lnk -> lower\tdir:
core.rmdir(&pid, p("/lnk")); core.mkdir(&pid, p("/lnk"), 0o755);
core.readdir_plus(&pid, p("/lnk"));                    // Ok(["inner.txt"])
```

`tests::windows_links::lower_layer_links::a_removed_lower_junction_is_gone_and_its_target_stays`
makes the directory and creates a file in it, but never lists it, so it passes.

## Suggested direction

Mark a directory made over a whiteout opaque (keep the whiteout, or record
opacity on the node) and have every merged-view reader — the listings and
`branch_directory_has_entries` — skip the lower layer for an opaque
directory. Separately, a lower path that is a link should never be read as a
directory of the lower layer once the branch has removed the link.

## Related

- 0943c0a7d (a workspace directory is removed only when it is empty), which
  noted this.
- `issues/2026-10-06-the-branch-explicit-entry-points-cannot-delete-a-host-only-file-or-directory.md`.
