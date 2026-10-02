# Symbolic links created in the workspace cannot be followed, read back or given an absolute target

<!-- cspell:ignore junc symdir symfile tdir tfile ctarget getreparse reparsepoint -->

|             |                                                                                                                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M2/M3                                                                                                                             |
| Recorded    | 2026-10-03                                                                                                                                                                                                                     |
| Observed in | agent-harbor @ 7c7bae3b4 (`agents`); re-measured at d92ee7e60                                                                                                                                                                  |
| Area        | `crates/agentharborfs-core/src/vfs.rs` (`FsCore::validate_symlink_target`, `FsCore::resolve_path_impl`, `FsCore::symlink`); the shim's `CreateSymbolicLinkW` hook (`crates/agentharborfs-interpose-shim/src/windows/hooks.rs`) |

## Observed

Inside `ah agent sandbox`, `CreateSymbolicLinkW` on a workspace path (the
`mklink` / `mklink /D` primitive, with
`SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE`) is routed by the shim to
`agentharborfs-daemon` as a `Symlink` request, which creates an `FsCore`
symlink node. Measured, identically under `--fs-snapshots
agentharborfs-interpose` with the § 5.8 device map on and off and under
`--fs-snapshots agentharborfs-winfsp` (whose workspace paths are also routed
through the shim to the daemon):

| Cell                                                        | Host                    | Sandbox                   |
| ----------------------------------------------------------- | ----------------------- | ------------------------- |
| dir symlink, relative target `tdir` — create                | OK                      | OK                        |
| — `GetFileAttributesW`                                      | `0x410` (reparse point) | `0x10` (no reparse point) |
| — `FSCTL_GET_REPARSE_POINT`                                 | `symlink tdir`          | `ERR:1117`                |
| — read `link\inner.txt` (mid-path)                          | `INNER`                 | `ERR:1117`                |
| — create `link\new.txt` (mid-path)                          | OK                      | `ERR:1117`                |
| file symlink, relative target `tfile.txt` — create          | OK                      | OK                        |
| — `GetFileAttributesW`                                      | `0x420`                 | `0x80`                    |
| — read `link` (final component)                             | `TFILE`                 | `ERR:1117`                |
| dir symlink, absolute target `<ws>\tdir` — create           | OK                      | `ERR:5`                   |
| file symlink, absolute target `<ws>\tfile.txt` — create     | OK                      | `ERR:5`                   |
| dir symlink, absolute target outside the workspace — create | OK                      | `ERR:5`                   |

`1117` is `ERROR_IO_DEVICE`, the shim's mapping of an `EIO` answer from the
daemon (`error_map.rs`); which `FsCore` path produces the `EIO` was not
traced. `5` is `ERROR_ACCESS_DENIED`: `FsCore::validate_symlink_target` rejects
any target with a `Component::Prefix` (a drive letter or UNC prefix) with
`FsError::AccessDenied`. `FsCore::resolve_path_impl` returns
`FsError::NotADirectory` when a non-final component is a
`NodeKind::Symlink` ("we cannot traverse into an unresolved symlink"), so it
never follows a link in the middle of a path.

No host state changed in these cells (nothing written through a symlink
reached the host, and no link appeared in the host workspace).

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: "Create a symbolic link, junction or
mount point in the workspace" is virtualized as "A link stored in the branch.
Following it resolves through the session's own view, and the resolved target
is classified (§ 5.2) like any other path", and under **Transparency**
"operations succeed with the semantics they have outside the sandbox, and the
APIs that report on them answer as they would there". So: absolute Windows
targets are accepted; opening the link and any path through it resolves the
target (reads of `tdir\inner.txt` / `tfile.txt` succeed, a write lands in the
branch); `GetFileAttributesW` reports `FILE_ATTRIBUTE_REPARSE_POINT`; and
`FSCTL_GET_REPARSE_POINT` returns the symlink's target. A link whose target is
out of the workspace follows that target's class (a read-only passthrough
directory: read allowed, write denied).

§ 5.6 lists "junctions and reparse points" among the spellings the shim and
server must canonicalize consistently.

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs`, run on the host and in
the sandbox by `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`:

```sh
just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows \
  --no-capture --run-ignored only e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host
```

prints the side-by-side table above and fails (`cell(s) differ from the
host`). It is `#[ignore]`d as a known gap pointing here;
`e2e_windows_sandbox_links_in_the_workspace_behave_as_measured_in_m1` pins
today's cells and passes. (On 7c7bae3b4 `ah-cli` needs `--no-default-features
--features btrfs,embeddings` to compile on Windows — see
`2026-10-03-ah-cli-does-not-compile-on-windows-with-default-features.md`.)

## Suggested direction

M2 of the milestone: allow absolute Windows targets in `FsCore` (classifying
them when followed rather than refusing them when created), follow a symlink
node anywhere in `resolve_path_impl` through the branch's own view with a hop
limit (`FsError::TooManySymlinks` already exists), and have the open /
attribute / reparse-query paths report the node as a reparse point. The
trade-off is that `FsCore` path resolution, today purely lexical over the
branch tree, starts depending on link contents, which the § 5.2 classifier
must then see after resolution.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` (M1
  recorded this; M2/M3 fix it).
- `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 5.2, § 5.6.
- `2026-10-03-a-junction-created-in-the-workspace-writes-through-to-the-host.md`
  (junctions take a different path and escape to the host).
