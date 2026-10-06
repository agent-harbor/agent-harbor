# The branch-explicit entry points cannot delete a file or directory that only the host has

|             |                                                                                                                                                                                    |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                                               |
| Recorded    | 2026-10-06                                                                                                                                                                         |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                                                                                                                |
| Area        | `agentharborfs-core` (`FsCore::unlink_in_branch`, `FsCore::rmdir_in_branch`); their callers in `agentharborfs-winfsp-host`, `agentharborfs-fuse-host`, `agentharborfs-ffi` (FSKit) |

## Observed

On an overlay whose lower layer (the host workspace) holds `two/one.txt`,
`two/two.txt`, `top.txt` and an empty directory `empty/`, in a branch the
session has not written to (`FsCore` directly):

| Call (branch-explicit)                                                                 | Result          | The object afterwards (`getattr_in_branch`)          |
| -------------------------------------------------------------------------------------- | --------------- | ---------------------------------------------------- |
| `unlink_in_branch(/two/one.txt)`                                                       | `Err(NotFound)` | exists                                               |
| `unlink_in_branch(/top.txt)`                                                           | `Err(NotFound)` | exists                                               |
| `rmdir_in_branch(/empty)`                                                              | `Err(NotFound)` | exists                                               |
| `open_in_branch(/two/two.txt)` (copies it up), close, `unlink_in_branch(/two/two.txt)` | `Ok(())`        | **still exists** — listed again from the lower layer |

The branch's listings before and after are identical
(`/` = `[empty, top.txt, two]`, `/two` = `[one.txt, two.txt]`). For contrast,
the process-bound entry points on the same core remove them:
`unlink(/top.txt)` = `Ok(())`, `rmdir(/empty)` = `Ok(())`.

Both entry points resolve the path with `resolve_path_impl`, which sees only
the branch's own nodes, so a lower-only object is `NotFound`; and neither
whites out the lower entry when it removes a branch node (only the
directory arm does since 0943c0a7d, `whiteout_lower_after_rmdir`, and only
for a node it found), so a copied-up file comes back from below.

The WinFsp adapter's delete-on-close (`agentharborfs-winfsp-host`, `cleanup`)
calls exactly these for a `\branches\<id>\…` path — `rmdir_in_branch` for a
directory, `unlink_in_branch` otherwise — after the open copied the file up,
and logs the error ("delete-on-close failed") because a close cannot fail. The
FUSE adapter (`adapter.rs` `unlink` / `rmdir` under `/.branches/<id>/`) and
the FSKit FFI (`c_api.rs`) call them too. A workspace delete in a Windows
sandbox does not reach them — it goes through the shim on both transports
(Evidence) — and no Linux/macOS adapter run was made for this record.

## Expected

`AgentHarborFS.md` § "Copy-up Triggers & Whiteouts": removing a lower entry in
a branch whites it out "so it does not reappear"; a directory is removed when
the branch's merged view of it is empty, "for a directory only the lower layer
has as for an upper directory over a lower one". `Local-Sandboxing-on-Windows.md`
§ 1.2: deleting a file or directory in the workspace is "a change in the
branch", with the semantics it has outside the sandbox — `DeleteFileW` /
`RemoveDirectoryW` on an existing file or empty directory succeed and it is
gone. Both entry families of one `FsCore` should answer the same.

## Evidence

A temporary `agentharborfs-core` test (not committed), run with
`just test-rust-package-focused agentharborfs-core gaps_probe --no-capture`
on ec3e088bb:

```rust
let core = test_core_with_overlay(&temp); // lower: two/{one,two}.txt, top.txt, empty/
let pid = core.register_process(1000, 1000, 0, 0);
let b = core.branch_create_from_snapshot(core.snapshot_create(None)?, None)?;
core.unlink_in_branch(b, &pid, p("/two/one.txt"));        // Err(NotFound)
let h = core.open_in_branch(b, &pid, p("/two/two.txt"), &read)?; core.close(&pid, h)?;
core.unlink_in_branch(b, &pid, p("/two/two.txt"));        // Ok(()), still listed
core.rmdir_in_branch(b, &pid, p("/empty"));               // Err(NotFound)
```

End to end on Windows (a C probe under `cmd.exe /c` in `ah sandbox`, fresh
workspace, binaries built from ec3e088bb, both transports):
`DeleteFileW(top.txt)`, `DeleteFileW(two\one.txt)` and
`RemoveDirectoryW(empty)` all answer `OK` and the objects are gone, as on the
host. On both transports a workspace delete goes through the shim to the
daemon's process-bound `FsCore::unlink` / `rmdir`, not through these entry
points, so this does **not** reproduce through the Windows sandbox's
workspace path. It is reachable wherever an adapter serves
`/.branches/<id>/…` itself: the FUSE and FSKit adapters' branch
directories, and the WinFsp adapter for an operation that reaches its volume
past the shim.

## Suggested direction

Route both through the merged-view logic the process-bound `unlink` / `rmdir`
already use (lower lookup, emptiness via `branch_directory_has_entries`,
whiteout of the lower entry after removal), with the branch passed explicitly
rather than through a temporary pid binding. A regression test belongs beside
`tests::overlay_rmdir::rmdir_in_branch_counts_the_lower_entries_of_a_branch_directory`.

## Related

- 0943c0a7d (a workspace directory is removed only when it is empty), which
  noted this; its test comment: "the branch-explicit calls do not reach into
  a lower-only directory — `create_in_branch` under `mixed` is `NotFound`".
- `issues/2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target.md`.
