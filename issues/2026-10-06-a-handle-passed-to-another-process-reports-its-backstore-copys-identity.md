# A workspace handle passed to another process reports its backstore copy's identity, and one opened inheritable is not inherited

|             |                                                                                                                                                                                                                                                                                            |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Status      | open                                                                                                                                                                                                                                                                                       |
| Recorded    | 2026-10-06                                                                                                                                                                                                                                                                                 |
| Observed in | agent-harbor @ b079d924c                                                                                                                                                                                                                                                                   |
| Area        | `crates/agentharborfs-interpose-shim` (`windows/hooks.rs` `DuplicateHandle` / `resolve_unknown_handle_via_daemon`, `windows/process_hooks.rs` `CreateProcess*`, the `CreateFile*` / `NtCreateFile` / `NtOpenFile` open paths), `crates/agentharborfs-daemon` cross-process HANDLE tracking |

## Observed

A sandboxed process opens a workspace file, reads its handle's identity, and
hands a handle on the file to a child four ways. On both transports
(interpose with the § 5.8 map on, and WinFsp), for `one.txt` (an unmodified
host file) and `new.txt` (created in the session), the child never reads the
owner's identity — 48 violations, every way, file, class and transport:

- **Inherited, opened inheritable** (`CreateFileW` with
  `SECURITY_ATTRIBUTES::bInheritHandle = TRUE`, then
  `CreateProcessW(bInheritHandles = TRUE)`): the handle is **not
  inheritable** — `GetHandleInformation` reports flags `0x0` in the owner —
  so the child does not have it. Its value names nothing in the child
  (`ERR:6`, `NtQueryInformationFile` → `0xC0000008`), or another object of
  the child's: on one WinFsp run `ONE_INHERIT_OPEN_INFO=OK:00000000:0000000001e8c7c9`,
  a file of the child's own.
- **Inherited, made inheritable** (`SetHandleInformation(HANDLE_FLAG_INHERIT)`),
  **duplicated into a suspended child**, and **duplicated into a running
  child** that has already used the workspace: the child reads the handle's
  backstore copy, not the object.

```
(interpose/net-on) HOST_ONE_INFO=OK:8e1fb368:6000000002b77d4a
(interpose/net-on) ONE_OWNER_INFO=OK:8e1fb368:6000000002b77d4a
(interpose/net-on) ONE_INHERIT_OPEN_INFO=ERR:6
(interpose/net-on) ONE_INHERIT_SET_INFO=OK:8e1fb368:6000000005b77d55
(interpose/net-on) ONE_DUP_SUSPENDED_INFO=OK:8e1fb368:6000000005b77d55
(interpose/net-on) ONE_DUP_RUNNING_INFO=OK:8e1fb368:6000000005b77d55
(interpose/net-on) ONE_DUP_RUNNING_ID128=OK:108e1fd68e1fb368:0000000000b77d550000000000000005   (owner: …:00000000000000006000000002b77d4a)
(interpose/net-on) NEW_OWNER_INFO=OK:8e1fb368:0000800000000004
(interpose/net-on) NEW_DUP_SUSPENDED_INFO=OK:8e1fb368:6000000002b77d55
(winfsp)           ONE_OWNER_INFO=OK:8e1fb368:6000000002b77d57
(winfsp)           ONE_INHERIT_SET_INFO=OK:8e1fb368:6000000005b77d62
(winfsp)           NEW_DUP_RUNNING_INTERNAL=OK:6000000002b77d62   (owner: 0000800000000004)
```

`6000000005b77d55` and `6000000002b77d55` are the two files' copies in the
session backstore; `6000000002b77d4a` is the host file, which the owner
correctly reports (§ 5.8, since aab70be62).

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2 (transparency: the
software inside sees an ordinary Windows system) and § 5.8 "File identity": a
workspace object reports the identity the overlay gives it in every class
that carries one. A handle is the object, whichever process holds it, so a
process handed the handle reads the identity its owner reads. § 5.8 records
this as a known gap: "A handle the shim did not open — inherited by or
duplicated into another process — still reports its backstore copy's
index."

An open that asks for an inheritable handle gets one, as on the host
([`CreateFileW`](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew)
`lpSecurityAttributes`, `OBJ_INHERIT` for `NtCreateFile` / `NtOpenFile`,
[handle inheritance](https://learn.microsoft.com/windows/win32/procthread/inheritance)).
§ 1.2 is the spec; nothing in it carves out inheritance.

## Evidence

`e2e_windows_sandbox_a_passed_handle_reports_its_owners_identity` in
`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` (probe
`drive_alias_probe handoff`), run on b079d924c with the probe and test only:
48 violations, quoted above (capture
`ah-cli-agentharborfs-a_passed_handle_reports_its_owners_identity-*.log`).

Cause, read from the code:

- The daemon duplicates every forwarded handle into the opening process
  with `bInheritHandle = FALSE` (`windows_fd_open`), and the shim's open
  hooks drop the caller's inheritance request.
- The shim's identity lives in the opener's `HandleMap`
  (`FdState::file_index`). The M3.10 cross-process mechanism carries a
  passed handle's path and kind to the receiver, but not its identity, and
  the identity hooks (`GetFileInformationByHandle(Ex)`,
  `NtQueryInformationFile`) never ask about a handle they do not know.
  Inherited handles are not announced at all (the milestone's deferred
  "Shape B"), and a process that already connected does not learn of a
  later duplicate except on the sparse re-query schedule.

## Suggested direction

Carry the object's identity with the M3.10 announcement and resolve unknown
handles in the identity hooks; announce inherited handles from the
`CreateProcess*` hooks while the child is suspended; make a forwarded handle
inheritable when the open asked. An inheritance announcement can name a
value the child did not inherit (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), so
the receiver must check that its handle is the passed one before adopting
the entry — the WinFsp run above shows such a value naming another object.

## Related

- `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org` M3.10
  (cross-process `DuplicateHandle`), its "HANDLE inheritance" known
  limitation and Fix-2/Fix-3.
- aab70be62 (a workspace listing and handle report the object's identity),
  which recorded this gap in § 5.8.
