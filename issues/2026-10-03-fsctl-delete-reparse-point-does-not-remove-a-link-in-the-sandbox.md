# `FSCTL_DELETE_REPARSE_POINT` cannot remove a link created in the Windows sandbox

<!-- cspell:ignore junc symfile reparsepoint TFILE DELREP -->

|             |                                                                                                                       |
| ----------- | --------------------------------------------------------------------------------------------------------------------- |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3                       |
| Recorded    | 2026-10-03                                                                                                            |
| Observed in | agent-harbor @ fd684f836 (`agents`; the relevant code is unchanged at 30ccf95a3)                                      |
| Area        | the shim's `NtFsControlFile` hook (`windows/nt_hooks.rs`); `FsCore` (no operation removes a link node's reparse data) |

## Observed

`FSCTL_DELETE_REPARSE_POINT` on a link in the workspace, opened with
`FILE_FLAG_OPEN_REPARSE_POINT`, fails, and the link stays a link. Measured with
the same probe on the host and in `ah agent sandbox` (identical on all three
configurations):

| Cell                                    | Host                    | Sandbox                       |
| --------------------------------------- | ----------------------- | ----------------------------- |
| junction: delete with its own tag       | OK                      | `ERR:4390`                    |
| — afterwards: `GetFileAttributesW`      | `reparse=false`         | `reparse=true`                |
| — afterwards: `FSCTL_GET_REPARSE_POINT` | `ERR:4390`              | `OK mount-point`              |
| — afterwards: entries listed in it      | 0                       | 4 (the target's)              |
| junction: delete with the symlink tag   | `ERR:4394`              | `ERR:4390`                    |
| file symlink: delete                    | OK                      | `ERR:4390`                    |
| — afterwards: read the object           | `len=0` (an empty file) | `len=5` (the target, `TFILE`) |

`4390` is `ERROR_NOT_A_REPARSE_POINT`, `4394` `ERROR_REPARSE_TAG_MISMATCH`. The
handle names the empty placeholder the daemon serves a link on, which the shim
passes the control code to; the placeholder is no reparse point, so the file
system answers "not a reparse point", and nothing changes the link node.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 (Transparency): operations "succeed with
the semantics they have outside the sandbox". `FSCTL_DELETE_REPARSE_POINT`
removes the reparse point and leaves the file or directory; a wrong tag is
`STATUS_IO_REPARSE_TAG_MISMATCH`, a non-zero `ReparseDataLength` or a wrong
buffer size `STATUS_IO_REPARSE_DATA_INVALID`
(<https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point>).

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs`, cells `DELREP_*`, run by
`e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`) with the M3
probe on the fd684f836 product code.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M2
  notes ("`FSCTL_DELETE_REPARSE_POINT` is not mediated") and M3.
