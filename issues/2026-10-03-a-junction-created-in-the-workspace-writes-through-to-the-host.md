# A junction created in the workspace is a real reparse point in the backstore, and writes through it land on the host

<!-- cspell:ignore junc symdir symfile tdir tfile ctarget getreparse reparsepoint -->

|             |                                                                                                                                                                                                                                            |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M2/M3                                                                                                                                         |
| Recorded    | 2026-10-03                                                                                                                                                                                                                                 |
| Observed in | agent-harbor @ 7c7bae3b4 (`agents`); re-measured at d92ee7e60                                                                                                                                                                              |
| Area        | `crates/agentharborfs-interpose-shim/src/windows/nt_hooks.rs` (`NtFsControlFile` hook), `crates/agentharborfs-interpose-shim/src/windows/mod.rs` (`reparse_creation_escapes`), `agentharborfs-daemon` / `FsCore` backstore materialisation |

## Observed

Inside `ah agent sandbox`, a junction created **in the workspace** with the
`mklink /J` primitive (`CreateDirectoryW`, then `FSCTL_SET_REPARSE_POINT` with
an `IO_REPARSE_TAG_MOUNT_POINT` buffer on the opened directory) succeeds, and
is stored as a real NTFS mount-point reparse point on the session's backstore
copy of that directory. Opens below it are served by the daemon on the
backstore path, the kernel follows the reparse point, and they reach the
**host** target:

- a junction `ws\l_junc_ws` → `ws\tdir` (a workspace directory): writing
  `ws\l_junc_ws\via_junc_ws.txt` created `via_junc_ws.txt` in the **host**
  workspace's `tdir`, containing the payload `WRITTEN_THROUGH_LINK`;
- a junction `ws\l_junc_out` → an out-of-workspace directory (§ 5.2 read-only
  passthrough): writing `ws\l_junc_out\via_junc_out.txt` created that file in
  the **host** directory.

The same happens with the § 5.8 device map on and off, and under
`--fs-snapshots agentharborfs-winfsp` (which also routes workspace paths
through the shim to `agentharborfs-daemon`). Measured cells (sandbox, all three
configurations):

```text
JUNC_WS_CREATE=OK
JUNC_WS_ATTRS=OK 0x10 reparse=false
JUNC_WS_GETREPARSE=ERR:4390
JUNC_WS_READ=OK INNER
JUNC_WS_WRITE=OK …\l_junc_ws\via_junc_ws.txt
JUNC_OUT_READ=OK OUTSIDE
JUNC_OUT_WRITE=OK …\l_junc_out\via_junc_out.txt
host residue after the session: ["out:via_junc_out.txt", "ws:tdir/via_junc_ws.txt"]
```

The process inside the sandbox is also not shown the junction it made:
`GetFileAttributesW` reports a plain directory (`0x10`, no
`FILE_ATTRIBUTE_REPARSE_POINT`), and `FSCTL_GET_REPARSE_POINT` fails with
`ERROR_NOT_A_REPARSE_POINT` (4390) — consistent with the daemon opening the
backstore directory without `FILE_FLAG_OPEN_REPARSE_POINT`, so the handle it
forwards is the host target directory itself (inferred, not traced).

The reparse point in the backstore, read from the host while the session was
running (manual run, same probe):

```text
PS> Get-ChildItem -Force <backstore>
Name       Attributes              LinkType Target
l_junc_out Directory, ReparsePoint Junction C:\…\manual\out
l_junc_ws  Directory, ReparsePoint Junction C:\…\manual\ws\tdir

PS> fsutil reparsepoint query <backstore>\l_junc_ws
Reparse Tag Value : 0xa0000003
Tag value: Mount Point
Substitute Name:       \??\C:\…\manual\ws\tdir
```

After teardown both host files were still present (`out\via_junc_out.txt`,
`ws\tdir\via_junc_ws.txt`), and the targets' original files were intact.

The `NtFsControlFile` hook only refuses a reparse point whose link location is
**outside** the workspace (`reparse_creation_escapes`); the handle here names a
backstore path, which `workspace_absolute` translates to a workspace path, so
the call is passed through to NTFS on the backstore.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 ("Isolation without refusal"):

- **Isolation** — "Nothing a sandboxed process does changes host state
  outside the carve-outs the session declared (§ 5.2)". Neither target was a
  carve-out.
- "Create a symbolic link, junction or mount point in the workspace" is
  virtualized as "A link stored in the branch. Following it resolves through
  the session's own view, and the resolved target is classified (§ 5.2) like
  any other path." A write through `l_junc_ws` should land in the branch copy
  of `tdir`; a write through `l_junc_out` should be denied (read-only
  passthrough, § 5.2), as a direct write to that directory is.
- § 1.2 **Transparency** — the APIs that report on the link (attributes,
  `FSCTL_GET_REPARSE_POINT`) answer as they would outside the sandbox
  (host: `0x410 reparse=true`, `mount-point \??\<target>`).

§ 5.11 ("Mount points / directory junctions / directory symlinks onto the
workspace volume") states that "A reparse point created inside the workspace is
mediated by the daemon (an overlay node) and is not this vector"; the
measurement shows it is not mediated.

## Evidence

- Probe `crates/ah-cli/src/bin/workspace_link_probe.rs`, run by
  `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`:

  ```sh
  just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows \
    --no-capture --run-ignored only e2e_windows_sandbox_links_in_the_workspace_never_reach_the_host
  ```

  fails with "ISOLATION VIOLATION — writes through in-workspace links reached
  the host" for `interpose/net-on`, `interpose/net-off` and `winfsp`. (On
  7c7bae3b4 `ah-cli` needs `--no-default-features --features btrfs,embeddings`
  to compile on Windows — see
  `2026-10-03-ah-cli-does-not-compile-on-windows-with-default-features.md`.)
  The test is `#[ignore]`d as a known gap pointing here;
  `e2e_windows_sandbox_links_in_the_workspace_behave_as_measured_in_m1` pins
  the cells above and passes.

- The backstore listing and `fsutil` output above came from running the same
  probe under `ah sandbox --fs-snapshots agentharborfs-interpose`, followed by
  a 30-second sleep in the same sandboxed shell, and inspecting
  `AGENTHARBORFS_INTERPOSE_BACKSTORE` from the host during the sleep:

  ```sh
  ah sandbox --fs-snapshots agentharborfs-interpose -- bash -c \
    '<probe> <ws> <out> <carveout>; echo $AGENTHARBORFS_INTERPOSE_BACKSTORE; sleep 30'
  ```

## Suggested direction

M2/M3 of the milestone: store the junction as a link node in the branch (the
`NtFsControlFile` hook routes an in-workspace `FSCTL_SET_REPARSE_POINT` to the
daemon instead of passing it to NTFS), so nothing is ever materialized as a
reparse point in the backstore. Independently of that, the daemon could open
backstore objects with `FILE_FLAG_OPEN_REPARSE_POINT` and refuse to traverse a
reparse point it did not create, so a reparse point that does reach the
backstore by another route cannot redirect its opens to the host; the cost is
one more flag check on the open path.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` (M1
  recorded this; M2/M3 fix it).
- `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 5.2, § 5.11.
- `2026-10-03-symbolic-links-created-in-the-workspace-cannot-be-followed.md`
  (symbolic links take a different path: they become `FsCore` nodes).
