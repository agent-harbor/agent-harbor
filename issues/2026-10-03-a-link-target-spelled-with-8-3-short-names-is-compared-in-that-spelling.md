# A link target spelled with 8.3 short names is classified in that spelling

<!-- cspell:ignore symdir junc newdir -->

|             |                                                                                                 |
| ----------- | ----------------------------------------------------------------------------------------------- |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3 |
| Recorded    | 2026-10-03                                                                                      |
| Observed in | agent-harbor @ fd684f836 (`agents`; the relevant code is unchanged at 30ccf95a3)                |
| Area        | `crates/agentharborfs-core/src/vfs.rs` (`FsCore::expand_branch_links_counted`, `respell_under`) |

## Observed

A link in the workspace whose target names the workspace through its 8.3 short
spelling (`<ws-short>\tdir`, where `<ws-short>` is what `GetShortPathNameW`
answers for the workspace) does not reach the branch. Measured with every fixture on a volume that generates
8.3 names (this host's NTFS `C:`), identically on all three configurations:

| Cell                                                             | Host      | Sandbox           |
| ---------------------------------------------------------------- | --------- | ----------------- |
| dir symlink → `<ws-short>\tdir`: read `inner.txt` through it     | `INNER`   | `ERR:5`           |
| — write a file through it                                        | OK        | `ERR:5`           |
| junction → `<ws-short>\tdir`: read / write                       | OK / OK   | `ERR:5` / `ERR:5` |
| dir symlink → `<ws-short>\newdir` (created in the session): read | `NEWFILE` | `ERR:1117`        |

`expand_branch_links` decides whether a target is in the branch with a lexical
comparison against the workspace root (`respell_under`), so the short spelling
leaves the branch: it is classified as a read-only passthrough path (writes
denied), and an object that exists only in the branch is not found. A link to
a blacklisted file spelled short was read in the sandbox too, but that cell
fails for the separate reason recorded in
`2026-10-03-a-link-in-the-workspace-reads-a-blacklisted-file-from-the-host.md`.

## Expected

`Local-Sandboxing-on-Windows.md` § 5.6: "8.3 short names where enabled … must
canonicalize these consistently before policy lookup", and § 1.2: the resolved
target of a link is classified (§ 5.2) like any other path. The shim and the
WinFsp adapter already resolve short spellings with `ah-win-short-names`; the
daemon's link resolution does not.

## Evidence

Probe `crates/ah-cli/src/bin/workspace_link_probe.rs`, cells `SHORT_*` (given
`GetShortPathNameW` spellings by the test), run by
`e2e_windows_sandbox_links_with_short_name_targets_behave_as_on_the_host`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`) with the M3
probe on the fd684f836 product code.

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M2
  notes ("a target spelled through an 8.3 short name is compared in that
  spelling") and M3.
- `crates/ah-win-short-names` (the shared resolver).
