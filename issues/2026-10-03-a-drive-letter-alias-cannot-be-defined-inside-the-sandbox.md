# A drive-letter alias cannot be defined inside the Windows sandbox

<!-- cspell:ignore NTLINK -->

|             |                                                                                                                                                          |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M5                                                          |
| Recorded    | 2026-10-03                                                                                                                                               |
| Observed in | agent-harbor @ 8fc2cbcb1 (`agents`)                                                                                                                      |
| Area        | `crates/agentharborfs-interpose-shim/src/windows/hooks.rs` (`DefineDosDeviceW` / `DefineDosDeviceA` hooks), `nt_hooks.rs` (`NtCreateSymbolicLinkObject`) |

## Observed

Inside `ah agent sandbox`, `subst` and `DefineDosDevice` fail with
`ERROR_ACCESS_DENIED`, and so does a drive-letter `NtCreateSymbolicLinkObject`,
on every configuration — the interpose transport with the § 5.8 device map on
and off, and the WinFsp transport:

```text
ALIAS_GUARD=present version=1
Access denied - C:\Users\zahary\AppData\Local\Temp\m5alias-ws.bLgYte\a
SUBST_RC=1
QUERY_X=ERR:2
DEFINE_Y=ERR:5
QUERY_Y=ERR:2
READ_Y=ERR:3
NTLINK=ERR:0xc0000022
```

(`subst X: <ws>\a`, then `QueryDosDeviceW("X:")`; `DefineDosDeviceW(0, "Y:",
<ws>\a)`, its query and a read of `Y:\seed.txt`; `NtCreateSymbolicLinkObject`
of `\??\W:`. The same eight lines under `agentharborfs-interpose` with
`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1` and `=0`, and under
`agentharborfs-winfsp`.)

This is the interim refusal `b637d718f` added (§ 5.11, "A second drive letter
aliasing the workspace volume — Refuse creation"): the hooks refuse any
drive-letter (re)definition or removal. A build step that runs `subst` works
outside the sandbox and fails inside it.

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2 ("Isolation without
refusal"): defining a drive-letter alias (`subst`, `DefineDosDevice`) is
virtualized as "an entry in the session's private device map (§ 5.8), owned by
the session for its lifetime and visible only to the sandboxed process tree.
Paths through it are resolved before classification." Refusal is allowed only
where virtualization is not possible; § 5.11 marks this refusal as conflicting
with § 1.2.

So, with a private device map: the alias works as on a normal system, outlives
the process that defined it (as a `subst` drive does), every path through it
gets the class of where it leads, it never appears in the host's device map,
and it is gone after teardown. The measurement-only posture with the safety net
off has no private device map; there the request can only be refused, and that
belongs in § 2.1 as a limitation of that posture.

## Evidence

The new probe `crates/ah-cli/src/bin/drive_alias_probe.rs`
(`guard` / `define` / `query` / `read` / `nt-link` subcommands), run from a
`bash` inside `ah agent sandbox --fs-snapshots <transport>` with the binaries
built from `8fc2cbcb1`. The probe refuses to call `DefineDosDevice` unless the
injected shim exports its alias guard, so nothing can reach the host's device
map. The host's `subst` list was empty before and after.

## Suggested direction

The private directory and the launcher's own drive-letter entries already live
exactly as long as the session: `run_in_job_object_with_dlls_and_device_map`
holds their handles (`DeviceMapHandles`) until the job is drained. An alias
needs the same — a temporary symbolic link lives as long as a handle to it — so
the launcher can own aliases too: the shim's hooks ask it to create or remove
the entry in the private directory, and it holds the handle until removal or
teardown.

Two things the refusal currently hides become reachable once aliases exist, and
need to come with the fix (inferred from the code, not measured):

- `dealias_drive_letter_path` resolves an alias only when it ends on the
  workspace or backstore volume; `subst X: <blacklisted dir on C:>` or
  `subst X: <carve-out>` would be classified by its `X:` spelling, which no
  class root names.
- Its per-process cache of what each letter resolves to never expires ("the
  device map is stable for the process lifetime"), which stops being true when
  another process can define a letter.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M5.
- `Local-Sandboxing-on-Windows.md` § 1.2, § 2.1, § 5.8, § 5.11 (interim note).
- `e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape`
  (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`), which
  pins that no alias reaches the host workspace.
