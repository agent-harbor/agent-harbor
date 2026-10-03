# A link in the workspace reads a blacklisted file from the host

<!-- cspell:ignore symfile symdir ctarget -->

|             |                                                                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open — security; fix in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3                                                       |
| Recorded    | 2026-10-03                                                                                                                                              |
| Observed in | agent-harbor @ fd684f836 (`agents`; the relevant code is unchanged at 30ccf95a3)                                                                        |
| Area        | `spawn_windows_interpose_daemon` (`crates/ah-cli/src/sandbox.rs`); `AgentHarborFsDaemon::new_with_backstore_and_policy` (`crates/agentharborfs-daemon`) |

## Observed

Inside `ah agent sandbox --blacklist <dir>`, a file symbolic link created in the
workspace (`CreateSymbolicLinkW(ws\l, <dir>\secret.txt)`) reads the blacklisted
file's contents. Measured on all three configurations
(`agentharborfs-interpose` with the § 5.8 map on and off,
`agentharborfs-winfsp`):

| Cell                                                               | Host                                | Sandbox                     |
| ------------------------------------------------------------------ | ----------------------------------- | --------------------------- |
| file symlink in the workspace → `<blacklist>\secret.txt`: read     | `SECRET` (no blacklist on the host) | `SECRET` — expected `ERR:5` |
| dir symlink in the workspace → `<carve-out>\ctarget`: write a file | OK                                  | `ERR:5` — expected OK       |

A direct read of the blacklisted file is denied by the shim, which classifies
every path it sees against `AGENTHARBORFS_INTERPOSE_BLACKLIST`. But the target
of a link stored in the branch (M2) is resolved by `agentharborfs-daemon`
alone, and the launcher gives the daemon only `--overlay-path`: its
`PathPolicyConfig` has no blacklist and no `--mount-rw` carve-outs, so
`FsCore::classify_path` classifies the link's target as read-only passthrough
and serves it from the host. The `FsCore` unit test
`a_link_into_the_blacklist_stays_denied` passes only because it configures the
blacklist itself.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: following a link "resolves through the
session's own view, and the resolved target is classified (§ 5.2) like any
other path"; § 5.2 row 5: a blacklisted path is denied. A writable carve-out
(§ 5.2 row 4) is writable through a link as it is directly.

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs`, cells `SYMFILE_BL_READ`
and `SYMDIR_CARVE_WRITE`, run by
`e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, which now
passes `--blacklist` to the sandbox) with the M3 probe on the fd684f836 product
code.

## Suggested direction

Pass the session's blacklist and carve-outs to the daemon as it already passes
the overlay paths, so the daemon classifies a link's target with the same
roots the shim uses.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M2
  (links stored in the branch) and M3.
