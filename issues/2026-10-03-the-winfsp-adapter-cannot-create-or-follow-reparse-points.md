# The WinFsp adapter does not implement reparse points, so no link can be created on a path it serves

<!-- cspell:ignore junc symdir symfile tdir tfile ctarget getreparse reparsepoint -->

|             |                                                                                                                         |
| ----------- | ----------------------------------------------------------------------------------------------------------------------- |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M4                         |
| Recorded    | 2026-10-03                                                                                                              |
| Observed in | agent-harbor @ 7c7bae3b4 (`agents`); re-measured at d92ee7e60 and 4484bfc30                                             |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs` (`VolumeParams` setup, `impl FileSystemContext for AgentHarborFsWinFsp`) |

## Observed

The adapter mounts its volume with `.reparse_points(false)` and its
`FileSystemContext` implements none of WinFsp's reparse-point callbacks
(`get_reparse_point`, `set_reparse_point`, `delete_reparse_point`, nor
reparse resolution during lookup). Any link operation that reaches the
adapter fails.

With the § 5.8 device map on — the default posture, under both
`--fs-snapshots agentharborfs-winfsp` and `agentharborfs-interpose` — every
drive the session's policy names is redirected into the WinFsp branch, so a
writable carve-out (`--mount-rw`) on such a drive is served by the adapter.
Creating a link inside the carve-out, measured with the same probe on the
host and in the sandbox:

| Cell (inside `--mount-rw <carveout>`)                                      | Host              | net ON (`winfsp`, `interpose`) | net OFF (`interpose`) |
| -------------------------------------------------------------------------- | ----------------- | ------------------------------ | --------------------- |
| dir symlink `l_carve_symdir` → `ctarget` (`CreateSymbolicLinkW`)           | OK, reads `c.txt` | `ERR:1`                        | OK, reads `c.txt`     |
| junction `l_carve_junc` → `<carveout>\ctarget` (`FSCTL_SET_REPARSE_POINT`) | OK, reads `c.txt` | `ERR:set-reparse:1`            | OK, reads `c.txt`     |

`1` is `ERROR_INVALID_FUNCTION`, the Win32 mapping of
`STATUS_INVALID_DEVICE_REQUEST`, the answer for a file-system control the
volume does not support (which NTSTATUS the WinFsp driver returned was not
captured). With the device map off the carve-out is the host volume and
both succeed — so the failure is the adapter's, not the shim's (the shim's
boundary refusal answers `ERROR_ACCESS_DENIED`, 5). The existing
`e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape` records
the same `ERR:1` for its control junction under net ON, and § 5.11 already
notes that the WinFsp branch "does not implement `FSCTL_SET_REPARSE_POINT`".

Links created **in the workspace** do not reach the adapter on either
transport: under `--fs-snapshots agentharborfs-winfsp` the shim still routes
workspace paths to `agentharborfs-daemon` (measured: `Spawning
agentharborfs-daemon for interpose sandbox session` in the `winfsp` run's log,
and identical per-cell results to the interpose runs), so their defects are
recorded separately. The adapter is reached by everything the shim does not
mediate: carve-outs and other passthrough paths on a redirected drive, image
loads, processes the shim cannot inject into, and future hook gaps.

### Re-measured for M4 (2026-10-03, `agents` @ 4484bfc30)

Confirmed on the latest `agents` before the fix, with the same probe and the
then-ignored
`e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host` (fixtures on
`D:`, the drive the § 5.8 map then redirects). With the map off every
`CARVE_*` cell matches the host (M3). With it on — interpose net-on and
WinFsp, identical — the adapter still has no reparse-point support:

| Cell (inside `--mount-rw <carveout>`)                         | Host                      | net ON (`interpose`, `winfsp`) |
| ------------------------------------------------------------- | ------------------------- | ------------------------------ |
| `CARVE_JUNC*_CREATE` (5 junctions, `FSCTL_SET_REPARSE_POINT`) | `OK`                      | `ERR:set-reparse:1`            |
| `CARVE_SYMDIR_CREATE`, `CARVE_SYMDIR_WS_CREATE`               | `OK`                      | `OK`                           |
| `CARVE_SYMDIR_ATTRS`, `CARVE_SYMDIR_WS_ATTRS`                 | `OK reparse=true`         | `ERR:5`                        |
| `CARVE_SYMDIR_GETREPARSE`, `CARVE_SYMDIR_WS_GETREPARSE`       | `OK symlink`              | `ERR:5`                        |
| `CARVE_SYMFILE_WS_ATTRS`                                      | `OK reparse=true`         | `OK reparse=false`             |
| `CARVE_SYMFILE_WS_GETREPARSE`                                 | `OK symlink`              | `ERR:1`                        |
| `CARVE_READBACK_JUNC_READ` (write through the junction)       | `OK WRITTEN_THROUGH_LINK` | `ERR:2`                        |

Reads and writes through the symbolic links that do get created behave as on
the host (the shim follows carve-out links itself, M3). Why a directory
symbolic link is created at all while a junction is not, and why it then
answers `ERR:5`: the adapter serves the new link as a passthrough object and
re-opens it on the host with `std::fs`, which follows it — opening a directory
as a file is `ERROR_ACCESS_DENIED` — and reports it as a plain file, because
`Metadata::is_dir` is false for a link; the file symbolic link is reported as a
plain file (`reparse=false`), and `FSCTL_GET_REPARSE_POINT` reaches WinFsp's
default `STATUS_INVALID_DEVICE_REQUEST` (`ERR:1`). Two further defects on the
same path, found while reading the adapter: a host junction in a passthrough
directory is **listed** as a plain file (same `is_dir` cause), and the
adapter's defence-in-depth classifier resolves a link at the _final_ component
too, so the attributes of a carve-out junction into the blacklist are denied,
which NTFS allows.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: "Create a link inside a writable host
carve-out — Created on the host — the carve-out is host state by declaration —
with every access through it classified by its resolved target", and under
**Transparency** link operations "succeed with the semantics they have outside
the sandbox". Refusal is allowed "only where virtualization is not possible",
recorded in § 2.1 with the mechanism that would lift it; this one is neither
recorded there nor impossible (WinFsp supports reparse points:
<https://winfsp.dev/doc/> — `FSP_FSCTL_VOLUME_PARAMS::ReparsePoints` and the
`GetReparsePoint` / `SetReparsePoint` / `DeleteReparsePoint` /
`ResolveReparsePoints` members of `FSP_FILE_SYSTEM_INTERFACE`).

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs` (cells `CARVE_*`), run
by `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`:

```sh
just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows \
  --no-capture --run-ignored only e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host
```

lists the `CARVE_*` cells that differ from the host for `interpose/net-on`
and `winfsp` (re-measured for M2 on 2026-10-03: `CARVE_SYMDIR_CREATE` now
succeeds there, but the link it leaves answers `ERR:5` to
`GetFileAttributesW` and `FSCTL_GET_REPARSE_POINT`; `CARVE_JUNC_CREATE` still
fails `ERR:set-reparse:1`).
`e2e_windows_sandbox_links_in_the_workspace_behave_as_measured_in_m1` pins
them (`LINK_PROBE_CARVEOUT_KNOWN_TODAY`) and passes. (On 7c7bae3b4 `ah-cli`
needed `--no-default-features --features btrfs,embeddings` to compile on
Windows; fixed by
`fix(zfs,windows): stub mounted_dataset_mountpoint`.)

## Suggested direction

M4 of the milestone: enable `ReparsePoints` on the volume and implement the
callbacks over the same `FsCore` link nodes M2 introduces for the branch, and
for a carve-out path pass the reparse operation through to the host object
(it is host state by declaration). The adapter's
`classify_for_branch` → `resolve_reparse_target` already resolves a host
reparse point before § 5.2 enforcement; that must keep applying to links the
adapter itself creates.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` (M1
  recorded this; M4 fixes it).
- `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 2.1, § 5.8,
  § 5.11; `specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md`.
- `2026-10-03-symbolic-links-created-in-the-workspace-cannot-be-followed.md`,
  `2026-10-03-a-junction-created-in-the-workspace-writes-through-to-the-host.md`
  — both closed by M2 (links in the workspace are `FsCore` link nodes); see
  the milestone's M2 notes.
