# A branch archive loses the kind of each Windows link

<!-- cspell:ignore symdir tdir -->

|             |                                                                                                 |
| ----------- | ----------------------------------------------------------------------------------------------- |
| Status      | open — fix planned in `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3 |
| Recorded    | 2026-10-03                                                                                      |
| Observed in | agent-harbor @ fd684f836 (`agents`; the relevant code is unchanged at 30ccf95a3)                |
| Area        | `crates/agentharborfs-core/src/archive.rs` (`walk_and_archive`, `import_branch_archive`)        |

## Observed

Since M2 a link node has a kind — symbolic link, directory symbolic link,
junction (`LinkKind`). `export_branch_archive` writes every link as a bare tar
`Symlink` entry, and `import_branch_archive` recreates every one with
`symlink_in_branch`, i.e. as a file symbolic link. A round trip of a branch
holding one link of each kind:

```text
assertion `left == right` failed: /l_symdir lost its target or kind through the archive
  left: ("tdir", Symlink)
 right: ("tdir", DirectorySymlink)
```

A junction comes back as a file symbolic link as well (it fails after the
directory symbolic link in the same test). Inferred from tar's format: an
absolute Windows target (`\??\C:\dir`) goes through tar's `/`-separated link
name, which does not hold that spelling reliably.

## Expected

Not specified for archives. Proposed: an exported branch is the branch —
`Local-Sandboxing-on-Windows.md` § 1.2 stores "a link in the branch", and the
link's kind is what makes it report and behave as the link it is; an import
must restore it.

## Evidence

`test_archive_round_trip_keeps_each_link_kind` in
`crates/agentharborfs-core/src/archive.rs`, run on the fd684f836 code:

```sh
just test-rust-package-focused agentharborfs-core test_archive_round_trip_keeps_each_link_kind
```

## Related

- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` M3.
