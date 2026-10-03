# A junction in a writable carve-out writes to a read-only host directory

<!-- cspell:ignore junc -->

|             |                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------- |
| Status      | open — security; fix in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3 |
| Recorded    | 2026-10-03                                                                                        |
| Observed in | agent-harbor @ fd684f836 (`agents`; the relevant code is unchanged at 30ccf95a3)                  |
| Area        | the shim's path classifier (`canonicalize_for_daemon`, `is_carveout` in `windows/mod.rs`)         |

## Observed

With the § 5.8 device map off (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`, the
posture where the classifier alone confines the session), a sandboxed process
creates a junction in a `--mount-rw` carve-out pointing at an
out-of-workspace directory that is **read-only passthrough** (§ 5.2 row 3),
and writes a file through it. The write lands in that host directory:

```text
interpose/net-off: ["out:via_carve_junc_out.txt"]   (host residue after the session)
CARVE_JUNC_OUT_WRITE   host: OK   sandbox: OK
```

The shim refused only carve-out links whose target was in the workspace or a
blacklisted directory (`reparse_creation_escapes`); this one was created, and
every later access through it is classified lexically: `<carve-out>\junc\x` is
a carve-out path, so the write passes through and the kernel follows the
junction to the host directory.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: a link inside a writable host carve-out
is "created on the host … with every access through it classified by its
resolved target"; § 5.2 row 3: read-only passthrough paths are not writable.

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs`, cell
`CARVE_JUNC_OUT_WRITE` and the host-residue check, run by
`e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host_without_the_device_map`
and `e2e_windows_sandbox_links_in_the_workspace_never_reach_the_host`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`) with the M3
probe on the fd684f836 product code. With the map on the junction cannot be
created at all (the WinFsp adapter has no reparse points,
`2026-10-03-the-winfsp-adapter-cannot-create-or-follow-reparse-points.md`).

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3
  (links in a writable carve-out).
