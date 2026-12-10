# Spec-vs-implementation audit: ah-ahfs (specs/AgentHarborFS/), 2026-12-10

<!-- cspell:ignore branchs imbl processs sharings uncarried -->

Session `audit-ah-ahfs` (on the audit host, under the audit manager), which took over from the retired
`audit-ah-ahfs` (that session made no ledger and no commits). Audited at
`origin/agents` = `3ea0520f05330c74cc36ccda864aff357c76988d` (cited `@3ea0520f05`).
Method: code reading with `rg` over the tip's tree and `git grep`/`git show` at the
tip. Nothing was built or run. Before drafting, each finding was checked against
`issues/`, the specs' own status notes, the milestone files and the audit manager's claim
ledger (`audit-claim`).

Classes: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS. The tables below
list only the rows that are not IMPLEMENTED.

## Totals

22 of 22 specs audited (the CodeReview record and `pjdfstest.baseline.json` are out of scope; see the end).
Requirements: 374 implemented / 78 differ / 38 missing / 9 unspecified / 29 contradict.
59 issues filed. Five are security findings, each reported to the audit manager:

- `ah agent fs branch enter` runs the command unsandboxed on macOS;
- a security record held until its fix lands;
- a security record held until its fix lands;
- a security record held until its fix lands;
- a security record held until its fix lands.

A sixth, an import that never checks its manifest against the URL, is an integrity finding.
The specs and code were rechecked at `origin/agents` from the mirror at 13:57 EET: the tip was still
`3ea0520f05`, so no finding was dropped.

## Sections

| Spec                                             | Lines   | Status                                                    | impl / differs / missing / unspec / contradicts | Issues filed                                                           |
| ------------------------------------------------ | ------- | --------------------------------------------------------- | ----------------------------------------------- | ---------------------------------------------------------------------- |
| AgentHarborFS.md                                 | 475     | done (sub-agent)                                          | 16 / 14 / 4 / 1 / 3                             | see core section                                                       |
| AgentHarborFS-Core.md                            | 718     | done (sub-agent)                                          | 16 / 11 / 1 / 0 / 2                             | see core section                                                       |
| AgentHarborFS-Core-Testing.md                    | 346     | done (sub-agent)                                          | 9 / 4 / 2 / 0 / 1                               | see core section                                                       |
| AgentHarborFS-Permissions.md                     | 118     | done (sub-agent)                                          | 15 / 5 / 1 / 0 / 0                              | see core section (1 SECURITY)                                          |
| AgentHarborFS-Persistence.md                     | 417     | done (sub-agent)                                          | 28 / 5 / 2 / 0 / 1                              | see core section                                                       |
| Cross-Machine-Branch-Sharing.md                  | 380     | done (sub-agent)                                          | 29 / 14 / 9 / 4 / 3                             | 15 (3 security-relevant)                                               |
| AgentHarborFS-CLI.md                             | 160     | done                                                      | 6 / 4 / 2 / 0 / 2                               | 6 (shared with Control-Messages)                                       |
| AgentHarborFS-Control-Messages.md                | 251     | done                                                      | 12 / 2 / 1 / 0 / 3                              | see CLI                                                                |
| Branch-Directory-Architecture.md (Status: Draft) | 537     | done                                                      | 9 / 3 / 4 / 0 / 2                               | 3 (+1 folded into the CLI surface issue)                               |
| AgentHarborFS-Snapshots-and-Branching.md         | 601     | done (spot-checked: mostly "should/will" blueprint prose) | 12 / 0 / 1 / 0 / 0                              | 0                                                                      |
| AgentHarborFS-Backing-Storage-Lifecycle.md       | 494     | done                                                      | 8 / 1 / 4 / 0 / 1                               | 1                                                                      |
| AgentHarborFS-FUSE-Adapter.md                    | 172     | done (sub-agent)                                          | 33 / 5 / 2 / 0 / 0                              | 5                                                                      |
| AgentHarborFS-FsKit-Adapter.md                   | 143     | done (sub-agent)                                          | 17 / 5 / 0 / 1 / 0                              | 3 (1 SECURITY)                                                         |
| FsKit-Resource-Management.md                     | 247     | done (sub-agent)                                          | 12 / 2 / 0 / 1 / 0                              | 2                                                                      |
| AgentHarborFS-WinFsp-Adapter.md                  | 180     | done (sub-agent)                                          | 22 / 1 / 0 / 1 / 4                              | 1                                                                      |
| macOS-FS-Hooks.md                                | 121     | done (sub-agent)                                          | 60 hooked symbols / 0 / 2 / 1 / 0               | 1                                                                      |
| Windows-FS-Hooks.md                              | 158     | done (sub-agent)                                          | 40 / 0 / 2 / 0 / 0                              | 0 (only Recommended/Optional hooks missing)                            |
| Retarget-Behavior-Linux.md / -Windows.md         | 85 / 90 | done (sub-agent)                                          | 3 / 0 / 0 / 0 / 2 each                          | 1                                                                      |
| Cygwin-Binary-Rebasing.md                        | 289     | done (sub-agent)                                          | 10 / 0 / 1 / 0 / 2                              | 1                                                                      |
| AgentHarborFS-Per-process-FS-mounts.md           | 307     | done                                                      | 14 / 2 / 0 / 0 / 1                              | 0 new (folded into the hard-link, branch-enter and CLI-surface issues) |

## Findings

### specs/AgentHarborFS/AgentHarborFS-CLI.md and AgentHarborFS-Control-Messages.md

Checked:

- the `ah agent fs` clap tree (`crates/ah-cli/src/agent/fs.rs`) and the control transport (`crates/ah-cli/src/transport.rs`);
- the SSZ request/response unions and version validation (`crates/agentharborfs-proto`);
- the control dispatchers of the FUSE host (`handle_control_ioctl`), the interpose daemon (`daemon.rs`, including the bound-channel gate), the WinFsp host and the FSKit FFI (`af_control_request`);
- `snapshot.delete` (EBUSY, an unknown id succeeds with 0 reclaimed), the version-2 lists, `host.identity`, and the control file's mode and ownership.

| Requirement                                                                                                                                                                                                                                                                                                                                                                                 | Class                                                                       | Where                                                                                                                                                                                       | Issue                                                                                                                                                                                                                                                                                                   |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah agent fs` snapshot/branch command surface (`--from`, `--branch`, `--mount` required, `snapshot create/list`; server.md's `bind`/`exec`; BDA's `branch path`, `--format`, `--materialization`)                                                                                                                                                                                           | CONTRADICTS + DIFFERS                                                       | CLI.md:19-57; server.md:4108-4111; Branch-Directory-Architecture.md:290-330; `fs.rs:170-262`                                                                                                | `issues/2026-12-10-three-specs-give-three-different-ah-agent-fs-branch-and-snapshot-command-surfaces-and-none-matches-the-cli.org`                                                                                                                                                                      |
| `backstore.*`, `policy.*`, `snapshot.native`, `snapshot.copy_active` (no request variant, no CLI); `interpose.set/get` (served by no host)                                                                                                                                                                                                                                                  | MISSING                                                                     | CM:26-53, CLI.md:35-57,75-83,112-113; `messages.rs:20-358`, `adapter.rs:2527`, `daemon.rs:2963`                                                                                             | `issues/2026-12-10-the-backstore-policy-snapshot-native-copy-active-and-interpose-control-operations-are-specified-but-no-server-serves-them.org`                                                                                                                                                       |
| `interpose get/set`: output `{forwarding,...}`, non-zero exit on failure, `--forwarding` flag                                                                                                                                                                                                                                                                                               | DIFFERS                                                                     | CLI.md:47-51,78-79,127-130; `fs.rs:1064-1189`                                                                                                                                               | `issues/2026-12-10-ah-agent-fs-interpose-get-and-set-exit-0-when-every-request-fails-and-print-only-log-lines.org`                                                                                                                                                                                      |
| `branch create` outputs `{id,name,parent}`; `branch list` items carry `parent`; the client asks at version 2                                                                                                                                                                                                                                                                                | DIFFERS                                                                     | CLI.md:68-69,142-143; CM:240-243; `fs.rs:784-890`                                                                                                                                           | `issues/2026-12-10-ah-agent-fs-branch-create-prints-its-branch-id-as-a-log-line-not-the-json-the-spec-shows-so-the-documented-jq-pipeline-gets-nothing.org`                                                                                                                                             |
| `branch enter` runs the command sandboxed with the branch as root, seeing only the branch                                                                                                                                                                                                                                                                                                   | MISSING (security-relevant; plan M9/M12 still `planned`)                    | CLI.md:28-30,70-74; `fs.rs:893-1062`                                                                                                                                                        | `issues/2026-12-10-ah-agent-fs-branch-enter-does-not-confine-the-command-to-the-branch-and-on-macos-runs-it-unsandboxed.org` (reported to the audit manager)                                                                                                                                            |
| Framing `(u16 version, u32 length)` vs the code's `(u32 LE length)` plus an in-SSZ version string; CM:60 vs CM:227; per-op Windows IOCTLs on `\\.\X:` vs one code on the control file; FSKit XPC (CLI.md) vs xattr on the control file (CM) vs xattr on the mount root (code); CM:86 WinFsp `bind_process_to_branch` vs CM:20; errors as `-errno` vs an SSZ error under a zero ioctl return | CONTRADICTS + DIFFERS                                                       | CM:20-22,60,67,77-108,225-228; CLI.md:15,89-125,157-160; `transport.rs:195-414`, `adapter.rs:2536,4537-4545`                                                                                | `issues/2026-12-10-the-agentharborfs-control-transport-and-framing-sections-describe-a-wire-the-code-does-not-speak.org`                                                                                                                                                                                |
| "Validate SSZ payloads ... limit name lengths"                                                                                                                                                                                                                                                                                                                                              | MISSING (minor)                                                             | CLI.md:153, CM:116; `validation.rs` checks only versions                                                                                                                                    | not filed: names are bounded by the 4 KiB kernel-transport buffer                                                                                                                                                                                                                                       |
| FUSE control access is restricted (root-only, or per-user policy in the adapter)                                                                                                                                                                                                                                                                                                            | DIFFERS (minor)                                                             | CLI.md:152, CM:114; `adapter.rs:1676-1692` (0600, owner `default_uid`), `open` and `ioctl` do no uid check, and production mounts disable `default_permissions` (`fuse_manager.rs:821-824`) | not filed: production mounts are not `allow_other` (`ah-fs-snapshots/src/agentharborfs.rs:1043`), so FUSE's same-uid rule applies; a sandboxed same-uid process can still reach the unbound control file, which CM:213-219 acknowledges as WA3n (per-branch control endpoints of the kernel transports) |
| `fskit-host` `xpc_control.rs` panics with `todo!()` on most requests                                                                                                                                                                                                                                                                                                                        | UNSPECIFIED (dead code: the dispatcher is referenced only by its own crate) | `crates/agentharborfs-fskit-host/src/xpc_control.rs:90-140`                                                                                                                                 | not filed; mentioned in the MISSING issue above                                                                                                                                                                                                                                                         |

Implemented as specified: `snapshot.create` (an optional `branch_id`; otherwise the
caller's or the default branch), the version-2 `snapshot.list`/`branch.list` in the
FUSE, daemon, WinFsp and FFI servers, `snapshot.delete` (EBUSY while a dependent
branch exists, an unknown id succeeds with 0 reclaimed), `host.identity` (WinFsp; the
others answer with an error), version rejection (`validate_request`), the
`.agentharborfs/control` ioctl on FUSE with a private code, the FSKit `user.afs.rpc`
xattr, and the bound-channel refusals spot-checked in `daemon.rs:3930-4090`
(`interpose.set`, `backstore.status`, `daemon_state.*`, `branch.delete`,
`close_session`, `branch.endpoint`).

### specs/AgentHarborFS/Branch-Directory-Architecture.md

Checked: the FUSE host's layout and its reserved inodes (`adapter.rs:108-121`),
`lookup`/`readdir` for branch paths, `generate_inode` (`path_classify.rs:144`),
`BranchId` formatting (`types.rs:228`), the branch-aware `link`/`rename`/`symlink`
wrappers (`adapter.rs:865-945`) and the core's `link_in_branch` and
`validate_symlink_target`. Also checked: the stubs for `branch.bind`/`branch.unbind`
and the plan `milestones/AgentHarborFS/Branch-Directory-Architecture.plan.org`
(M1-M6 completed; M7-M13 planned, with stale deliverables such as "Add
Request::BranchList", which already exists).

| Requirement                                                                                                                         | Class                                                         | Where                                                                                                         | Issue                                                                                                                                                                     |
| ----------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cross-branch hard links prevented (Per-process:287); branches never pollute each other                                              | DIFFERS                                                       | `adapter.rs:936-945` (`branch_link` drops the source's branch id), `vfs.rs:18615`                             | `issues/2026-12-10-a-hard-link-from-one-agentharborfs-branch-directory-into-another-links-the-target-branchs-file-of-the-same-name-instead-of-failing-exdev.org`          |
| Cross-branch symlinks rejected at creation (BDA:245-251,501)                                                                        | CONTRADICTS (Local-Sandboxing-on-Windows §1.2/§5.2) + DIFFERS | `vfs.rs:4366-4377` accepts every target                                                                       | `issues/2026-12-10-branch-directory-architecture-says-cross-branch-symlinks-are-rejected-at-creation-but-the-core-accepts-every-target-by-design.org`                     |
| `branch.list_directories`, `branch.get_path`, and an "existing" `snapshot.restore`                                                  | MISSING / CONTRADICTS                                         | BDA:352-373; `messages.rs`                                                                                    | `issues/2026-12-10-branch-directory-architecture-names-branch-list-directories-branch-get-path-and-an-existing-snapshot-restore-control-message-none-of-which-exists.org` |
| CLI `branch create/list/path/enter` options (`--materialization`, `--format`, `--id/--name`, `--isolation`, `--uid/--gid`)          | DIFFERS                                                       | BDA:286-350                                                                                                   | folded into `issues/2026-12-10-three-specs-give-three-different-ah-agent-fs-branch-and-snapshot-command-surfaces-and-none-matches-the-cli.org`                            |
| `/.agentharborfs/aliases/` symlinks; `/snapshots/`                                                                                  | MISSING                                                       | BDA:93-101,46-48                                                                                              | not filed: the plan's "Deferred Features (Optional in Spec)" defers both                                                                                                  |
| Per-branch control endpoint `/branches/<id>/.agentharborfs/control`                                                                 | MISSING                                                       | BDA:76-90                                                                                                     | not filed: CM:213-219 acknowledges it as WA3n                                                                                                                             |
| "Remove `branch.bind`/`branch.unbind` handlers completely (not even error stubs)"; no PID-based branch lookup in FUSE/FSKit/WinFsp  | DIFFERS                                                       | FUSE `adapter.rs:2418-2429` (stub), `:2495` (still unbinds by pid); WinFsp `main.rs:3136`; FFI `c_api.rs:902` | not filed: plan M7/M8 `planned`                                                                                                                                           |
| Reserved inodes "4+ generated"                                                                                                      | DIFFERS (trivial)                                             | the control file holds inode 4 (`adapter.rs:118`)                                                             | not filed                                                                                                                                                                 |
| Inode algorithm `rotate(branch) ^ node`                                                                                             | DIFFERS (stronger)                                            | `generate_inode` also mixes in a path hash                                                                    | not filed: distinct per branch as required                                                                                                                                |
| Mount root holds only `branches/`, `.agentharborfs/`, `snapshots/`; "Default branch path: /branches/0000000000000000/ instead of /" | DIFFERS                                                       | `root_directory_entries` (`adapter.rs:1318-1360`) also lists the core's `/` entries                           | `issues/2026-12-10-the-fuse-mount-root-also-serves-the-callers-process-bound-branch-beside-branches-and-agentharborfs.org` (filed under FUSE-Adapter)                     |

### specs/AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md

A 2024-style blueprint: most statements are "should/will/we might". Checked the concrete
"Branch Identification" rules against the core. A branch records its snapshot and its
genesis parent (`branch_list`, v2 lists). `branch_delete` deletes only that branch
(`vfs.rs:7440`). A snapshot with a live dependent is EBUSY (`snapshot_delete_reclaiming`,
`vfs.rs:6965`). An orphan snapshot is released with its last dependent
(`release_implicit_snapshot`, `vfs.rs:7365`), and an orphan without dependents stays
until `snapshot.delete`. All IMPLEMENTED. Present in the core: case-sensitivity mode
(`config.rs` `CaseSensitivity`), named streams, POSIX locks in the core, and branch and
snapshot limits as configuration (`FsLimits.max_branches`/`max_snapshots`). The limits
are MISSING in effect: `max_branches` and `max_snapshots` are read nowhere outside
config and test fixtures (`git grep` at the tip). Filed with the core specs:
`issues/2026-12-10-the-max-branches-and-max-snapshots-limits-are-accepted-and-never-enforced.org`. Not checked: the platform test-suite
compliance claims (WinFsp IfsTest, pjdfstest, FSX) and Windows change notifications
(the WinFsp FSD raises them for in-volume operations; there is no
`FspFileSystemNotify` for out-of-band changes).

### specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md

| Requirement                                                                                                                                            | Class                                                                     | Where                                                                                                                                                                                                                                                                    | Issue                                                                                                                                                |
| ------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| §6 `[agentharborfs.backing_storage/resource_pool/archival]` keys; §3 pool population/acquisition; §5 archival before discard; §4 `ah agent fs unmount` | MISSING (no status in the spec)                                           | `config.rs:1200-1250` types only, and the closed `config.schema.json` has no `agentharborfs` table; `pool.rs` `acquire` has no caller; `preserve_owned_fskit_mounts_in_pool() == false`; `export_branch_archive` has no caller; the command is `ah system unmount-fskit` | `issues/2026-12-10-the-backing-storage-lifecycle-configuration-keys-are-read-by-nothing-and-its-resource-pool-and-archival-lifecycles-never-run.org` |
| §1 per-branch storage and spill-over                                                                                                                   | MISSING (acknowledged)                                                    | the spec's own "Current State ... must change"; Adapter-Thinning milestone :411                                                                                                                                                                                          | not filed                                                                                                                                            |
| §7 session-backstore lease/sweep                                                                                                                       | IMPLEMENTED (Windows), with Linux/macOS acknowledged in "Not yet covered" | `session_backstore.rs` (`create_new`, `try_lock_shared`, `sweep_backstore_base`); daemon `--backstore-lease`                                                                                                                                                             | none                                                                                                                                                 |
| §2 FSKit device allocator (`DeviceExtent`, `ExtentMap`, `ContentDescriptor`, `BumpSegment`, `DeviceAllocator`, `af_blockmap_file`)                     | IMPLEMENTED (present; not exercised here)                                 | `agentharborfs-core/src/device_allocator.rs`, `c_api.rs`, `AgentHarborFsVolume.swift`                                                                                                                                                                                    | none                                                                                                                                                 |
| §4 mount discovery (`fskit_mount_paths.rs`, `scripts/test-filesystems-config.sh`, `AGENTHARBORFS_FSKIT_MOUNT_POINT`)                                   | IMPLEMENTED                                                               | as named                                                                                                                                                                                                                                                                 | none                                                                                                                                                 |

### specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md

Checked: the Windows drive-shaped layout and device map (`branch_create_with_prefix`,
`other_drive_view_name`/`parse_other_drive_view_name`, `ah-win-device-map`
`bind_current_process_to_device_map`, the three named tests in
`crates/ah-sandbox-windows/tests/device_map_lifetime.rs`,
`AGENTHARBORFS_DEVICE_MAP_DIRECTORY` in the shim, and `WinFspOverlayDeviceMap`). All
are present. Rows that are not IMPLEMENTED: "Enter Branch Operation" (the sandbox makes
the branch the root; :70-79) went into the branch-enter issue; the `--from-snapshot`
spelling (:83,260) went into the CLI-surface issue; "Prevent hardlinks across branch
boundaries" (:287) went into the hard-link issue; "Delete" (:84) has no
`ah agent fs branch delete` command, and the delete operation exists only as a
control request (not filed: the Lifecycle list does not name a command).

## Cross-Machine-Branch-Sharing (sub-agent, merged)

### specs/AgentHarborFS/Cross-Machine-Branch-Sharing.md (380 lines)

Checked: the whole spec read against `crates/agentharborfs-cas/src/lib.rs`,
`crates/agentharborfs-core/src/types.rs`, `crates/ah-rest-server/src/agentharborfs_snapshots.rs`
(read from the object store), `handlers/agentharborfs.rs`, `server.rs` routes,
`middleware/tenant.rs` (share-bearer exemption), `crates/ah-rest-api-contract` types,
`crates/ah-rest-client` (blob read, share delete), `crates/ah-recorder` (`format.rs`,
`snapshot_payload.rs`), `crates/ah-cli` (`record_snapshot_cmd.rs`, `rest_branch_cmd.rs` share,
`server/executor_workspace.rs` SnapshotManifest/SnapshotBlob), `handlers/switch_os.rs`,
`ide-plugins/vscode/src/uri-handler.ts`, `agentharborfs-core` `export_node_materialized`,
milestones M28-M33, M39, M40, and `specs/Hosted-Tenant-Isolation.md` (design rule 12, §The
server's own filesystem, §The server's network position).

Verified IMPLEMENTED (29), each by reading its call chain:

- CAS: BLAKE3 hashing, fixed 1 MiB chunk store, pin/unpin.
- `ah1s` wire format: lower-case base32, no padding, optional base-10 size (REST `contentId`).
- The delta-hash algorithm (as a library).
- Rendezvous: `GET {rendezvous.url}/hosts/{id}`, every endpoint and token alias, the proxy
  object (`mode`, `sourceHostId`), the `X-Agent-Harbor-Source-Host` and
  `X-Agent-Harbor-Proxy-Mode` headers, and the host-id charset and length check.
- Query tokens ignored in multi-tenant mode: Bearer header only, and shares minted without
  the token in the URL.
- Routes: branch manifest (with ETag), snapshot manifest, blob, status, imports POST,
  imports DELETE (unpins blobs), share POST (URL plus a separate token, TTL, expiry,
  revocation), issuance audit log.
- Import manifest pagination by prefix and cursor.
- Lazy fetch: single-flight; local CAS reuse in single-user mode; verify, store and pin
  blobs of 1 MiB or less.
- Design rule 12:
  - possession-only reads for tenant imports;
  - "not carried" for offline AHR imports;
  - status and prefetch counts and the blob route judged by possession;
  - an import's AHR export reads through the import;
  - a share of an import is checked against possession (unreachable, see below).
- Hosted executor: manifest served by the executor; `?snapshot=` blob released only after
  `require_session_snapshot` and `require_blob_in_snapshot`.
- Manifest tree validation: no duplicates, nothing under a file or symlink entry, no
  `..` or absolute paths.
- Static materialization: exclusive create, per-component `lstat`/`mkdir`, read-only
  modes without setuid.
- AHR records `0x10`, `0x11` (algorithm, hash, compressed and uncompressed size) and
  `0x12`.
- Full mode carries every blob.
- CLI: `--include-snapshot none|slim|full` with default `none`, and
  `ah agent record import` registering an import.
- `ah branch share --expires`, default 24 h.
- Compression by Accept-Encoding: tower `CompressionLayer`, Brotli and gzip.
- Local-only regime does no remote fetch: every host-less URL is refused.
- VS Code `fs/branch` and `fs/snapshot` URIs reach `POST /imports`.

| Requirement                                                                                                       | Class                       | Where (spec:line / code:line)                                                                                                         | Issue                                                                                                                                                 |
| ----------------------------------------------------------------------------------------------------------------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| —                                                                                                                 | SECURITY                    | —                                                                                                                                     | a security record held until its fix lands                                                                                                            |
| —                                                                                                                 | SECURITY                    | —                                                                                                                                     | a security record held until its fix lands                                                                                                            |
| Manifest hash cross-checked against the URL identifier; Integrity                                                 | MISSING (security-relevant) | spec:189, 320-322 / `agentharborfs_snapshots.rs:2528-2556`, 3235, 5009-5023                                                           | `issues/2026-12-10-an-import-never-checks-its-manifest-against-the-url-identifier-so-a-source-or-relay-can-substitute-a-whole-tree-undetected.org`    |
| Verify `H(bytes)==hash` for chunked blobs (>1 MiB)                                                                | DIFFERS                     | spec:90, 201 / `agentharborfs_snapshots.rs:4008-4022`; cas lib.rs:249-264                                                             | `issues/2026-12-10-lazy-import-rejects-every-file-larger-than-1-mib-as-a-hash-mismatch-because-it-verifies-chunked-blobs-with-a-flat-blake3.org`      |
| `ah1b` branch ids; base32 `ah1s` Merkle (inode, xattr, chunk, dir layers); manifest `h_inode` and base reference  | DIFFERS                     | spec:59, 76-93, 189 / cas lib.rs:526-556, 684-691; `agentharborfs_snapshots.rs:754-765`, 4856-4971, 5241-5257; `switch_os.rs:345-356` | `issues/2026-12-10-shared-identifiers-are-not-the-specs-ah1b-is-never-issued-and-ah1s-b3-is-computed-two-incompatible-ways.org`                       |
| Inode metadata (mode, mtime) and stable ids; full AHR gives the "exact workspace state"                           | DIFFERS                     | spec:66-67, 91, 283 / agentharborfs-core vfs.rs:6837-6853; `agentharborfs_snapshots.rs:5110-5119`, 4973-4982                          | `issues/2026-12-10-rest-snapshot-content-is-materialized-without-modes-or-mtimes-so-imports-lose-executable-bits-and-identical-trees-get-new-ids.org` |
| URL forms: no host (local-only permalink, Phase 1), `/<path>`, `fs/task/<id>`                                     | MISSING                     | spec:118-128, 172-174, 318, 350 / `agentharborfs_snapshots.rs:2959-2987`; vscode uri-handler.ts:80, 112                               | `issues/2026-12-10-agent-harbor-fs-urls-require-host-and-refuse-the-path-and-task-forms-so-no-local-only-permalink-exists.org`                        |
| Periodic GC of expired imports; configurable TTL; bookmark/editor pins                                            | MISSING                     | spec:233 / cas lib.rs:331-392 (no caller); `agentharborfs_snapshots.rs:549`                                                           | `issues/2026-12-10-imported-agentharborfs-blobs-are-never-garbage-collected-because-nothing-runs-the-cas-ttl-gc.org`                                  |
| Slim selection (merge-base, `record.snapshot.include`, overridable exclusions)                                    | DIFFERS                     | spec:269-275 / `record_snapshot_cmd.rs:261-319`, 378-402                                                                              | `issues/2026-12-10-slim-ahr-export-carries-files-changed-against-the-live-workspace-head-not-the-branch-merge-base-and-has-no-include-allowlist.org`  |
| Prefetch runs in the background and skips default-excluded directories                                            | DIFFERS                     | spec:229, 241, 364 / `agentharborfs_snapshots.rs:3833-3901`; handlers:359-373                                                         | `issues/2026-12-10-prefetch-blocks-until-every-blob-is-fetched-aborts-on-the-first-failure-and-warms-default-excluded-directories.org`                |
| `ah branch share … [--token]` gives the URL and the token                                                         | DIFFERS                     | spec:131, 312, 342 / `rest_branch_cmd.rs:261-263`, 3589-3608                                                                          | `issues/2026-12-10-ah-branch-share-ignores-token-and-prints-only-the-url-so-against-a-multi-tenant-server-the-bearer-token-is-never-shown.org`        |
| Audit log on every share-token use                                                                                | DIFFERS                     | spec:367 / `agentharborfs_snapshots.rs:1284-1305`, 2456-2507; tenant.rs:234-246                                                       | `issues/2026-12-10-agentharborfs-share-token-use-is-never-audit-logged-only-issuance-and-revocation-are.org`                                          |
| A share of an import                                                                                              | DIFFERS                     | spec:206 / `agentharborfs_snapshots.rs:2364-2367`, 1890-1900, 6072-6095                                                               | `issues/2026-12-10-a-share-of-an-imported-branch-cannot-be-created-because-create-share-looks-the-branch-up-only-among-local-branches.org`            |
| `status: proposed` and `[status:proposed]` goals though built                                                     | CONTRADICTS                 | spec:3, 21-33 / milestones M28-M33, M39, M40 completed                                                                                | `issues/2026-12-10-cross-machine-branch-sharing-is-marked-proposed-though-most-of-it-is-built-and-its-control-message-operations-are-not.org`         |
| Control ops `blob.fetch`, `branch.import`, `branch.list_imports`                                                  | MISSING                     | spec:39, 247 / agentharborfs-proto messages.rs:21                                                                                     | same file as the row above                                                                                                                            |
| Examples: `token=` in the query; `ah1d:` prefix; ULID id; non-base32 root                                         | CONTRADICTS                 | spec:62, 131 vs 154-163, 308                                                                                                          | `issues/2026-12-10-cross-machine-branch-sharings-own-examples-put-the-share-token-in-the-url-and-use-identifier-forms-its-scheme-does-not-define.org` |
| M28 milestone says `ah1s:b3:<hex>` against the spec's base32                                                      | CONTRADICTS                 | spec:59 / Editor-Support.milestones.org:1400                                                                                          | folded into the identifier issue                                                                                                                      |
| `--include-snapshot=none` keeps the export behaviour; AHR carries the session recording                           | DIFFERS                     | spec:261, 296 / `record_snapshot_cmd.rs:96-101`                                                                                       | DUP: claim cli-c `issues/2026-12-10-ah-agent-record-export-include-snapshot-none-writes-an-empty-ahr-and-ignores-the-session.org`                     |
| Lazy fetch per chunk of a chunked file                                                                            | DIFFERS                     | spec:197 / `agentharborfs_snapshots.rs:4417-4426`                                                                                     | not filed (performance; noted in the >1 MiB issue)                                                                                                    |
| Slim import: an uncarried blob gives a "404 style" error, then remote fallback                                    | DIFFERS                     | spec:275 / `agentharborfs_snapshots.rs:3945-3957`, 2870-2874                                                                          | not filed (returns 500 `fetch-needed-offline`; an uploaded AHR names no source, and the hybrid pointers are Phase 2)                                  |
| No-FUSE receiver: lazy imports                                                                                    | DIFFERS                     | spec:191, 277 / `agentharborfs_snapshots.rs:3312-3324`, 3821-3831                                                                     | not filed (macOS builds compile FUSE out; lazy imports fail there; platform decision not stated in the spec)                                          |
| Account-linked regime: the receiver's own AH credentials are attached                                             | DIFFERS                     | spec:308 / `agentharborfs_snapshots.rs:2237`, 2995, 3248-3250                                                                         | not filed (only a request, URL or rendezvous token is sent; the rendezvous token may be the intended carrier, per M39)                                |
| Editors fetch sub-tree manifests on demand                                                                        | MISSING                     | spec:363 / `agentharborfs_snapshots.rs:3198-3240`                                                                                     | not filed (the receiver fetches the full manifest in one request; Risks row)                                                                          |
| Share token scope "optionally a path subset"                                                                      | MISSING                     | spec:312 / `agentharborfs_snapshots.rs:328-359`                                                                                       | not filed (spec says optional)                                                                                                                        |
| Share revocation from the CLI                                                                                     | MISSING                     | spec:314 / rest-client client.rs:1091 has no CLI caller                                                                               | not filed (noted in the `ah branch share` issue)                                                                                                      |
| Hybrid `vcs-delta-plus-pointers`                                                                                  | MISSING                     | spec:287-289                                                                                                                          | not filed (spec marks Phase 2/4)                                                                                                                      |
| E2E encryption against the rendezvous                                                                             | MISSING                     | spec:32, 354                                                                                                                          | not filed (Phase 5, planned)                                                                                                                          |
| The source blob route re-hashes every visible snapshot's whole content on each request (`blob_visible_to_tenant`) | UNSPECIFIED                 | `agentharborfs_snapshots.rs:2061-2122`, 5025-5127                                                                                     | not filed (performance; no spec bound)                                                                                                                |
| Rendezvous host id may be `.` or `..` (lookup URL collapses to `{rendezvous}/`)                                   | UNSPECIFIED                 | spec:129 / `agentharborfs_snapshots.rs:3062-3088`                                                                                     | not filed (low; stays on the operator's rendezvous)                                                                                                   |
| FUSE import shows manifest `mode & 0o7777` (setuid bits) and uid 0 by default                                     | UNSPECIFIED                 | `agentharborfs_snapshots.rs:4299-4332`                                                                                                | not filed (harmless only if the mount is `nosuid`; fuser mount defaults not verified)                                                                 |

Counts: impl 29 / differs 14 / missing 9 / unspec 4 / contradicts 3.
Filed: 15 drafts. DUP: 1.

Not checked:

- Runtime behaviour: nothing was built or run. In particular, the EIO on files over
  1 MiB follows from reading the code, as does the premise of a security record
  held until its fix lands.
- fuser's default mount flags (`nosuid`, `nodev`) when the server runs as root.
- Emacs and Vim URI handlers: only VS Code was read; the milestones describe the
  others.
- WebUI and editor "Share" gestures (Phase 6).
- macOS FSKit (Model A) and Windows behaviour.
- Generic snapshot routes resolving executor-held snapshots through the registry
  (left to the Hosted-Tenant-Isolation audit).
- Brotli/zstd: only the CompressionLayer's presence was confirmed; zstd support was
  not.

## Core specs (sub-agent, merged)

### specs/AgentHarborFS/AgentHarborFS.md

Checked: CoW snapshot/branch model (`NodeTables::fork`, imbl tables); branch-directory routing (`path_classify.rs`);
the whiteout, opaque-directory, rename and rmdir functions the spec names (all present); Lazy/Eager materialization
and `require_reflink`; `LowerFs` trait; copy-up triggers and metadata seeding; pass-through reads (`open`,
`open_in_branch`); path policies (blacklist, carve-out, read-only passthrough, Deny) through `classify_path` and
`fd_open_inner`; interpose binding (launcher env bind fails closed in the shim; kernel-ancestry inheritance in
`adopt_connection_binding`); backstore modes, including RamDisk provisioning in core, the daemons and the umbrella
crate; capability negotiation; copy-up policy knobs; FUSE passthrough default and the code references; who opens
host files under interpose; interpose store lifecycle.

| Requirement                                                                                                                                                                     | Class                             | Where (spec:line / code:line)                                                                                   | Issue                                                                                                                                                                                                                                               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------- | --------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Pure reads pass through, no upper object (`open_in_branch`)                                                                                                                     | DIFFERS                           | :62,:112,:131,:257 / vfs.rs:9378-9402                                                                           | DUP: adapter draft                                                                                                                                                                                                                                  |
| "Once a file is read ... uses the branched copy" vs "no branch state is created by reads"; non-branch `FsCore::open` also copies up; byte-copy reads the whole file into memory | CONTRADICTS (+DIFFERS)            | :130 vs :62,:112,:131,:257 / vfs.rs:9234-9244, 2973-2984                                                        | `issues/2026-12-10-agentharborfs-md-contradicts-itself-on-whether-a-read-may-copy-a-lower-file-into-the-branch.org`                                                                                                                                 |
| Metadata-only change makes a metadata overlay, no data copy                                                                                                                     | DIFFERS                           | :121,:277 / vfs.rs:3021-3048; config.rs:968 (`copyup_mode` never read)                                          | `issues/2026-12-10-a-metadata-only-change-to-a-lower-only-file-copies-its-data-and-the-copyup-mode-setting-is-never-read.org`                                                                                                                       |
| Copy-up owner/group seeded from lower                                                                                                                                           | DIFFERS                           | :118,:266,:275 / vfs.rs:2883-2886 (re-own)                                                                      | DUP: adapter draft                                                                                                                                                                                                                                  |
| —                                                                                                                                                                               | DIFFERS                           | —                                                                                                               | a security record held until its fix lands                                                                                                                                                                                                          |
| RamDisk: core provisions ramdisk, falls back to in-memory upper on failure                                                                                                      | DIFFERS                           | :197-204,:259 / storage.rs:1483-1510; agentharborfs/src/modes/interpose.rs:205                                  | `issues/2026-12-10-a-ramdisk-backstore-fails-every-core-it-reaches-and-never-falls-back-to-an-in-memory-upper.org`                                                                                                                                  |
| —                                                                                                                                                                               | SECURITY                          | —                                                                                                               | a security record held until its fix lands                                                                                                                                                                                                          |
| Eager upperization ladder (clone, bounded copy, decline)                                                                                                                        | DIFFERS                           | :67 / vfs.rs:9606-9690, 9970-10002                                                                              | `issues/2026-12-10-unix-interpose-opens-skip-the-clone-bounded-copy-decline-ladder-and-never-report-forwarding-unavailable-as-efbig.org`                                                                                                            |
| Read-only passthrough writes denied with EROFS                                                                                                                                  | DIFFERS                           | :239 / interpose-shim unix/mod.rs:4188-4191,213-216                                                             | `issues/2026-12-10-the-unix-interpose-shim-ignores-the-daemons-errno-so-a-write-to-a-read-only-host-path-fails-with-eio-not-erofs.org`                                                                                                              |
| A branch outlives its processes and is removed only when reclaimed (interpose)                                                                                                  | DIFFERS                           | :223-226 / `interpose_manager.rs:661,1056-1058`                                                                 | `issues/2026-12-10-an-interpose-sessions-store-is-deleted-when-the-snapshots-daemon-stops-so-interpose-branches-never-survive-a-restart.org`                                                                                                        |
| Memory-efficient storage with disk spillover                                                                                                                                    | MISSING                           | :52 / vfs.rs:8374-8379, storage.rs:236-243 (ENOSPC)                                                             | DUP: milestones/AgentHarborFS/Adapter-Thinning.milestones.org:411; issues/2026-12-10-the-backing-storage-lifecycle-configuration-keys-are-read-by-nothing-and-its-resource-pool-and-archival-lifecycles-never-run.org                               |
| Capability negotiation `cap.backstore` / `cap.fd_forwarding`                                                                                                                    | MISSING                           | :186-191 / (none)                                                                                               | `issues/2026-12-10-the-copy-up-strategy-knobs-capability-records-and-windows-acl-compat-mode-are-specified-but-do-not-exist.org`                                                                                                                    |
| `copyup.mode_strategy` / `copyup.acl_strategy`                                                                                                                                  | MISSING                           | :266-269 / (none)                                                                                               | same draft                                                                                                                                                                                                                                          |
| Windows copy-up Security Descriptor synthesis / `enable_windows_acl_compat`                                                                                                     | MISSING                           | :281 / config.rs:865 (never read)                                                                               | same draft                                                                                                                                                                                                                                          |
| FUSE passthrough "enable with `AGENTHARBORFS_FUSE_PASSTHROUGH=1`"; KBP default; code refs adapter.rs:1389, interpose-shim/src/macos/mod.rs                                      | DIFFERS (doc)                     | :398,:405,:431,:438 / config.rs:115-131; adapter.rs:686-698,1886                                                | `issues/2026-12-10-agentharborfs-md-says-fuse-passthrough-is-enabled-by-an-env-var-but-it-is-on-by-default-and-cites-code-that-moved.org`                                                                                                           |
| New objects owned from the caller identity (WinFsp uid 0, FSKit fallback)                                                                                                       | DIFFERS                           | :276 / winfsp main.rs:2357-2360                                                                                 | `issues/2026-12-10-the-winfsp-and-fskit-adapters-run-operations-under-their-own-identity-instead-of-the-callers.org`                                                                                                                                |
| Lazy is the default                                                                                                                                                             | CONTRADICTS (with Core.md)        | :139 vs Core.md:366 / config.rs:660                                                                             | `issues/2026-12-10-core-md-says-for-workspace-selects-eager-materialization-but-it-selects-lazy-as-agentharborfs-md-says.org`                                                                                                                       |
| Declined forward fails closed, no volume                                                                                                                                        | CONTRADICTS (with Persistence.md) | :67 vs Persistence.md:211-215                                                                                   | `issues/2026-12-10-persistence-md-says-a-declined-interpose-forward-falls-back-to-a-mounted-volume-while-the-core-specs-say-it-fails-closed.org`                                                                                                    |
| Snapshot/export: native snapshots if supported, else selective file copy                                                                                                        | DIFFERS                           | :260 / storage.rs:1261-1278 (`detect_native_snapshots` false, `snapshot_native` Unsupported)                    | not filed (persistent cores snapshot by O(1) table fork, which supersedes it; control ops are DUP: issues/2026-12-10-the-backstore-policy-snapshot-native-copy-active-and-interpose-control-operations-are-specified-but-no-server-serves-them.org) |
| Interpose core instantiated with overlay root at `/`                                                                                                                            | DIFFERS                           | :68,:166 / daemon.rs:1503-1521 (`lower_root` = workspace; outside paths mediated by categories)                 | not filed (intent, every path mediated, met by `classify_path`; wording)                                                                                                                                                                            |
| Complete path mediation; only data I/O bypasses                                                                                                                                 | DIFFERS                           | :176 / interpose-shim unix/mod.rs:4938-4962 (native opens of /nix/store, /proc, /sys, /etc/static, sandbox tmp) | not filed (deliberate, documented fast path; hooks-spec scope)                                                                                                                                                                                      |
| Large read-only lower file under scratch interpose served a lower fd                                                                                                            | UNSPECIFIED                       | — / vfs.rs:9970-9996                                                                                            | in the Unix ladder draft                                                                                                                                                                                                                            |

Counts: impl 16 / differs 14 / missing 4 / unspec 1 / contradicts 3

### specs/AgentHarborFS/AgentHarborFS-Core.md

Checked: Backstore Manager shape and provisioning; lower read-through and copy-up seeding; the interpose fd_open ladder
on Windows (`fd_open_copy_up`: clone size-independent, bounded copy, `ForwardingUnavailable`) and on Unix (scratch
`fd_open_inner`, persistent `fd_open_from_store`); wire errno (`FORWARDING_UNAVAILABLE_ERRNO` = 66) and shim
surfacing; `backstore_placement_for_workspace`; the Windows attribute functions; path categories, the classification
order and `PathPolicyConfig`; configuration structs and defaults; `FsError`; `StorageBackend`; the trait and type list;
the `FsCore` method list; events and `FsStats`; the C ABI; invariants (snapshot immutability via `get_mut`, crash
safety); limits.

| Requirement                                                                     | Class                 | Where                                                                       | Issue                                                                                                                                    |
| ------------------------------------------------------------------------------- | --------------------- | --------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `for_workspace` selects Eager ("user-facing default")                           | CONTRADICTS / DIFFERS | Core.md:362-367 / config.rs:647-664,1068-1071                               | `issues/2026-12-10-core-md-says-for-workspace-selects-eager-materialization-but-it-selects-lazy-as-agentharborfs-md-says.org`            |
| Configuration, error model, traits, FsCore signatures, C ABI                    | DIFFERS (doc)         | Core.md:241-413,469-587,625-697 / config.rs, error.rs, vfs.rs, `c_api.rs`   | `issues/2026-12-10-agentharborfs-core-md-describes-a-rust-api-config-error-model-and-c-abi-the-crate-does-not-have.org`                  |
| `OutsideWorkspacePolicy::Deny` (strict sandbox)                                 | DIFFERS               | Core.md:167-176 / vfs.rs:3882-3883                                          | `issues/2026-12-10-the-deny-outside-workspace-policy-is-never-read-so-a-strict-sandbox-still-reads-every-host-path.org`                  |
| `fd_open` ladder; decline surfaced as EFBIG                                     | DIFFERS               | Core.md:55-64,71-72 / vfs.rs:9606-9690,9970-10002; shim unix/mod.rs:245-246 | `issues/2026-12-10-unix-interpose-opens-skip-the-clone-bounded-copy-decline-ladder-and-never-report-forwarding-unavailable-as-efbig.org` |
| Read-only passthrough "Writes are rejected with EROFS"                          | DIFFERS               | Core.md:126,144 / shim unix/mod.rs:4188                                     | `issues/2026-12-10-the-unix-interpose-shim-ignores-the-daemons-errno-so-a-write-to-a-read-only-host-path-fails-with-eio-not-erofs.org`   |
| RamDisk Linux tmpfs / macOS hdiutil; `create_ramdisk`/`fallback_inmem`          | DIFFERS               | Core.md:15-21 / storage.rs:1483                                             | `issues/2026-12-10-a-ramdisk-backstore-fails-every-core-it-reaches-and-never-falls-back-to-an-in-memory-upper.org`                       |
| `read`: else lower handle, no upper materialization                             | DIFFERS               | Core.md:28-31 / vfs.rs:9401                                                 | DUP: adapter draft                                                                                                                       |
| Copy-up initializes the owner from lower                                        | DIFFERS               | Core.md:35-39 / vfs.rs:2883-2886                                            | DUP: adapter draft; see also a security record held until its fix lands                                                                  |
| Disk spillover                                                                  | MISSING               | Core.md:225,246-249 / vfs.rs:8374                                           | DUP: Adapter-Thinning.milestones.org:411                                                                                                 |
| `FsLimits.max_branches/max_snapshots`                                           | DIFFERS               | Core.md:251-255,679 / config.rs:38-42; vfs.rs:1297 (handles only)           | `issues/2026-12-10-the-max-branches-and-max-snapshots-limits-are-accepted-and-never-enforced.org`                                        |
| Crash safety: restart reopens the last committed transaction at an API boundary | DIFFERS               | Core.md:705 / persistence.rs:115-140; vfs.rs:14812-14818                    | `issues/2026-12-10-a-persistent-store-can-commit-half-an-unlink-and-recovery-never-sweeps-unreachable-objects.org`                       |
| `snapshot_native(label)` / `snapshot_copy(active_set)`                          | DIFFERS               | Core.md:24,201 / storage.rs:1261-1278                                       | not filed (see AgentHarborFS.md row; DUP of the control-op issue)                                                                        |
| Core.md:64 "interpose mounts no volume" vs its own WA3d status note :80-87      | CONTRADICTS           | Core.md:64 vs :80-87                                                        | not filed (the note acknowledges the gap until WA3d)                                                                                     |

Counts: impl 16 / differs 11 / missing 1 / unspec 0 / contradicts 2

### specs/AgentHarborFS/AgentHarborFS-Core-Testing.md

Checked: the named Windows T4/T8 tests exist in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` and
assert per-file counters keyed on `AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH`; the knobs
`AGENTHARBORFS_DISABLE_REFLINK` (`reflink.rs:154`) and `AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES` (`config.rs:1150ff.`)
exist; the post-WA3d name `e2e_windows_interpose_opens_a_large_lower_file_without_winfsp` does not exist (the spec
says it does not yet); core equivalents of U1 (`test_create_read_write_roundtrip`), U2
(`test_unlink_delete_on_close_semantics`), U3 (`test_snapshot_immutability`), U5 (`test_xattr_operations`); C1 as
Rust FFI round-trip tests (`agentharborfs-ffi/src/lib.rs`); R2 and the restart rows (`tests/persistence.rs`,
`agentharborfs-fuse-host/tests/persistent_store.rs`, `agentharborfs-e2e-tests/src/interpose_persistence.rs`); I2
against the FUSE control handler.

| Requirement                                                                                               | Class                              | Where                                                                                                                     | Issue                                                                                                                         |
| --------------------------------------------------------------------------------------------------------- | ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| U3/U4/C1/I2/I3/I4-FSKit/S1 bind the test PID to a branch through the adapter control plane                | CONTRADICTS                        | Core-Testing.md:83,91-92,130,149-150,160,174,180,278 vs Core.md:539-542, AgentHarborFS.md:208 / fuse adapter.rs:2416-2426 | `issues/2026-12-10-the-core-test-plans-bind-test-processes-to-branches-through-adapters-that-route-branches-by-path-only.org` |
| T1 / U7: no upper node after a pure read                                                                  | DIFFERS (unsatisfiable as written) | :12,:109-113 / vfs.rs:9244,9401                                                                                           | DUP: adapter draft (+ the AgentHarborFS.md contradiction draft)                                                               |
| U9: metadata overlay only                                                                                 | DIFFERS (unsatisfiable as written) | :121-124 / vfs.rs:3021                                                                                                    | covered by the metadata-only copy-up draft                                                                                    |
| R1: `bytes_spilled > 0`                                                                                   | DIFFERS (untestable)               | :191-195 / vfs.rs:8379                                                                                                    | DUP: Adapter-Thinning.milestones.org:411                                                                                      |
| T8 on Unix: decline names the limit                                                                       | DIFFERS                            | :19 / shim unix/mod.rs:245-246, persistent path has no decline                                                            | covered by the Unix ladder draft                                                                                              |
| T7 (RO reader sees a later writer)                                                                        | MISSING (test)                     | :18 / no test found                                                                                                       | not filed (behaviour holds in the common case; the snapshot-in-between case is Persistence.md's open question)                |
| Representative unit-test names (`create_read_write_roundtrip`, `snapshot_immutable_branch_writable`, ...) | MISSING (names)                    | :257-298 / equivalents use `test_` names                                                                                  | not filed (illustrative; the `bind_process_to_branch` part is in the bind draft)                                              |

Counts: impl 9 / differs 4 / missing 2 / unspec 0 / contradicts 1

### specs/AgentHarborFS/AgentHarborFS-Permissions.md

Checked: `enforce_posix_permissions`; owner→group→other selection (`mode_access_decisions`); the r/w/x bit map;
traverse x in `resolve_path_impl` (AccessDenied before NotFound); readdir r+x (`check_workspace_dir_listable`);
parent w+x for create/unlink/rename (`check_dir_permissions`, `ensure_parent_dir_allows_creation`); sticky rule;
`set_owner` (root-only uid change, group change to own groups, EPERM, setuid/setgid cleared, ctime); `set_mode`
(owner or root, ctime); `root_bypass_permissions` default false; unregistered-caller handling; identity sources in the
FUSE (`get_client_pid`), interpose daemon (`register_process`), WinFsp (`get_client_pid`) and FSKit
(`getCallingProcessIdentity`) adapters.

| Requirement                                                                     | Class    | Where                                                                                            | Issue                                                                                                                                           |
| ------------------------------------------------------------------------------- | -------- | ------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| —                                                                               | SECURITY | —                                                                                                | a security record held until its fix lands                                                                                                      |
| Identity includes supplementary groups; group class via any supplementary group | DIFFERS  | :8,:22 / daemon.rs:1630-1631, vfs.rs:3190-3192                                                   | `issues/2026-12-10-the-interpose-daemon-registers-each-client-without-its-supplementary-groups-so-group-access-through-them-is-refused.org`     |
| No identity → EPERM; never the adapter's own identity (WinFsp, FSKit, core)     | DIFFERS  | :8 / winfsp main.rs:2357-2360; FSKit AgentHarborFsVolume.swift:510-515,540-555; vfs.rs:4236-4239 | `issues/2026-12-10-the-winfsp-and-fskit-adapters-run-operations-under-their-own-identity-instead-of-the-callers.org`                            |
| Cached groups not reused across setgroups/exec/PID reuse (FUSE)                 | DIFFERS  | :8 / fuse adapter.rs:1075-1136                                                                   | DUP: issues/2026-11-30-the-fuse-adapter-reuses-a-processs-supplementary-groups-forever-so-a-dropped-group-or-a-reused-pid-keeps-authorizing.org |
| `enable_windows_acl_compat` true diverges on delete/share                       | MISSING  | :15-16,:78-80 / config.rs:865 (never read)                                                       | `issues/2026-12-10-the-copy-up-strategy-knobs-capability-records-and-windows-acl-compat-mode-are-specified-but-do-not-exist.org`                |
| `root_bypass`: "execute still requires at least one x bit"                      | DIFFERS  | :18 / vfs.rs:3460-3470 (bypass returns allow-all)                                                | not filed (low; FUSE hosts with `root_bypass` turn on kernel `default_permissions`, which applies the x-bit rule)                               |

Counts: impl 15 / differs 5 / missing 1 / unspec 0 / contradicts 0

### specs/AgentHarborFS/AgentHarborFS-Persistence.md

Checked: store layout (`store.lock` with explicit unlock, `meta.sqlite` WAL + `synchronous=FULL`,
`blobs/<ab>/<16-hex>` created `create_new` with random ids); the tables; scope deltas over imbl tables (O(1)
snapshot/branch); clone-before-writable-open (`eager_upperize_for_write`); reclamation (`blob_refs`, `garbage`,
`delete_branch`/`delete_snapshot`, the open-time sweep); snapshot.delete refused while a branch was made from it;
`created_within` persisted; group commit (1 s; fsync via FUSE; snapshot/branch create/delete; Drop and SIGTERM);
blob sync before the metadata commit, including the Windows write-handle flush; recovery steps 1-5; identifiers
(random, default branch `0000000000000000`); the configuration fingerprint (case, lower, visible subdir); hosts (FUSE
hosts default `persistent`, snapshots daemon HostFs→Persistent, REST `stores/<blake3[..32]>`, WinFsp
`--backstore persistent` with scratch default, interpose daemon `--backstore-mode Persistent` + `--branch-view`);
interposed opens served from blobs (`fd_open_from_store`); Testing rows 1-6 at core, FUSE and e2e interpose level.

| Requirement                                                                                                 | Class           | Where                                                                                                | Issue                                                                                                                                            |
| ----------------------------------------------------------------------------------------------------------- | --------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| Restart reopens a committed state; recovery mark-and-sweep of unreachable nodes (files unlinked while open) | DIFFERS         | :301-303,:320-323,:399-401 / persistence.rs:115-140; vfs.rs:14812-14818,993-1045; persist.rs:535-549 | `issues/2026-12-10-a-persistent-store-can-commit-half-an-unlink-and-recovery-never-sweeps-unreachable-objects.org`                               |
| Commit immediately on fsync/fdatasync (every transport)                                                     | DIFFERS         | :288-292,:19-23 / shim has no fsync hook; vfs.rs:12069-12074                                         | `issues/2026-12-10-an-interposed-fsync-never-reaches-the-core-so-a-persistent-store-does-not-commit-on-it.org`                                   |
| Survive restart/reboot; store stays on disk, never swept (interpose transport)                              | DIFFERS         | :14-17,:54-55,:351-356,:246-248 / `interpose_manager.rs:656-662,1056-1058,1162-1236`                 | `issues/2026-12-10-an-interpose-sessions-store-is-deleted-when-the-snapshots-daemon-stops-so-interpose-branches-never-survive-a-restart.org`     |
| Declined forward falls back to the mounted volume                                                           | CONTRADICTS     | :211-215 vs AgentHarborFS.md:67, Core.md:48-50,64                                                    | `issues/2026-12-10-persistence-md-says-a-declined-interpose-forward-falls-back-to-a-mounted-volume-while-the-core-specs-say-it-fails-closed.org` |
| "Interpose sessions are refused"; `open_persistent` refuses interpose; "Today ..." path-mirrored upper      | DIFFERS (stale) | :199-203,:283-284,:376-377 / vfs.rs:910-925,9586-9594; `interpose_manager.rs:1270-1299`              | same draft as above                                                                                                                              |
| New ids "checked against the store"                                                                         | DIFFERS         | :328-330 / types.rs:261-271, vfs.rs:6165,7071,7308 (random, unchecked)                               | not filed (64-bit random; collision ~2^-64)                                                                                                      |
| Snapshot record holds "transaction"                                                                         | MISSING         | :97-98 / persist.rs:339-352                                                                          | not filed (low; nothing reads it)                                                                                                                |
| Snapshot records repository + base commit; export/import as a delta; environment identity                   | MISSING         | :28-48,:59-60 / persist.rs:339-352 (no fields)                                                       | not filed (spec status: proposed; Cross-Machine scope)                                                                                           |

Counts: impl 28 / differs 5 / missing 2 / unspec 0 / contradicts 1

### Not checked

- Runtime behaviour on Windows (WinFsp, the ReFS clone/sparse fix, open-redirect/reparse) and macOS (FSKit
  extension, APFS RAM disk, clonefile snapshots): code read only.
- Performance targets and benchmarks (KBP ≥90%, metadata 10–20%, snapshot ≤300 ms/≤2 s, T3, T5, P1, fsbench),
  coverage ≥85%, mutation testing, CI lanes (CI1).
- In-VM / devcontainer coverage (AgentHarborFS.md:27-42; CLI scope); "a bound process cannot start an image the shim
  cannot load into"; the FUSE splice/fuser-fork claims.
- Windows parts of the interposed-fsync and errno findings (Windows shim not traced for `FlushFileBuffers`).
- Whether a branch record's whiteouts can be committed out of step with node changes (noted in the half-commit draft,
  not traced).

## Adapter specs (sub-agent, merged)

### specs/AgentHarborFS/AgentHarborFS-FUSE-Adapter.md

Checked: every `fuse_operations` row against `fuser::Filesystem` in
`crates/agentharborfs-fuse-host/src/adapter.rs` (init, lookup, getattr, statfs, open, create,
mknod, mkdir, unlink, rmdir, rename, symlink, link, readlink, read, write, flush, release, fsync,
setattr, xattrs, fallocate, copy_file_range, ioctl, access, readdir); the cache knobs from
`FsConfig.cache`; both host binaries' mount options; the branch layout, path resolution, inode
generation (`path_classify`), process identity and the control ioctl.

| Requirement                                                                               | Class                         | Where (spec:line / code:line)                                       | Issue                                                                                                                                                               |
| ----------------------------------------------------------------------------------------- | ----------------------------- | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rename(old,new,flags)`: NOREPLACE, EXCHANGE or ENOSYS                                    | DIFFERS                       | FUSE:40-41 / adapter.rs:4282, 913-921; vfs.rs:18053-18060           | `issues/2026-12-10-the-fuse-adapter-ignores-renameat2-flags-so-rename-exchange-overwrites-the-destination-instead-of-swapping.org`                                  |
| readdir: `filler` with the entry's type                                                   | DIFFERS                       | FUSE:82-84 / adapter.rs:3735-3739; types.rs:814-823                 | `issues/2026-12-10-the-fuse-readdir-reports-symlinks-below-a-branch-root-and-every-fifo-socket-and-device-node-as-regular-files.org`                                |
| `negative_timeout`, readdir+ (`FUSE_READDIR_PLUS`), `auto_cache`                          | MISSING (milestone says done) | FUSE:14,83,127-130 / adapter.rs:544-546, 2633-2768; main.rs:292-298 | `issues/2026-12-10-the-fuse-adapter-ignores-the-negative-ttl-readdir-plus-and-auto-cache-settings-it-is-specified-to-map.org`                                       |
| statfs "from stats() and limits/spill directory"                                          | DIFFERS                       | FUSE:64-65 / adapter.rs:3092-3121; vfs.rs:16445-16486               | `issues/2026-12-10-a-fuse-mount-reports-a-fixed-64-gib-volume-with-64-gib-free-for-hostfs-and-persistent-stores-whatever-the-host-disk-holds.org`                   |
| mount layout (root = branches/ + .agentharborfs/ only); branch resolution never PID-based | DIFFERS                       | FUSE:136-160 / adapter.rs:1318-1362, 2936, 3073, 3857               | `issues/2026-12-10-the-fuse-mount-root-also-serves-the-callers-process-bound-branch-beside-branches-and-agentharborfs.org`                                          |
| high-level `struct fuse_operations` (`use_ino`, `readdir_ino`, `fuse_context`)            | DIFFERS (doc)                 | FUSE:5,14,128 / fuser low-level API                                 | not filed separately (noted in the cache-knob draft)                                                                                                                |
| `lock`/`flock` → `FsCore::lock/unlock`                                                    | MISSING                       | FUSE:98-99 / no getlk/setlk/flock                                   | not filed: without `FUSE_POSIX_LOCKS`/`FUSE_FLOCK_LOCKS` the kernel keeps locks locally, native semantics on one host                                               |
| `.` / `..` in listings                                                                    | MISSING                       | FUSE:82-84 / adapter.rs readdir                                     | DUP: issues/2026-11-13-the-linux-fuse-adapter-omits-the-dot-and-dotdot-entries-from-every-directory-listing.org                                                     |
| cross-branch `link` / `rename`                                                            | DIFFERS                       | BDA / adapter.rs:913-945                                            | DUP: issues/2026-12-10-a-hard-link-from-one-agentharborfs-branch-directory-into-another-links-the-target-branchs-file-of-the-same-name-instead-of-failing-exdev.org |
| process identity (supplementary groups cached by pid)                                     | DIFFERS                       | FUSE:156-160 / adapter.rs:1075-1260                                 | DUP: issues/2026-11-30-the-fuse-adapter-reuses-a-processs-supplementary-groups-forever-so-a-dropped-group-or-a-reused-pid-keeps-authorizing.org                     |

Counts: impl 33 / differs 5 / missing 2 / unspec 0 / contradicts 0 (DUP rows not counted).

Not checked: behaviour on a live mount; macFUSE specifics; pjdfstest conformance.

### specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md

Checked: `AgentHarborFsUnary.swift` (probe/load/unload), `AgentHarborFsVolume.swift` (capabilities,
lookup/create/remove/rename/enumerate, open/read/write, xattrs, identity, control RPC),
`AgentHarborFSBridge.c`, `agentharborfs-ffi` (`af_fs_create`, `af_control_request`, the
`af_set_*` setters, `af_open`), the core's `open_in_branch` / copy-up, the CLI's FSKit transport,
`agentharborfs-fskit-host` (dead XPC stub).

| Requirement                                                                        | Class                       | Where (spec:line / code:line)                                                                                                             | Issue                                                                                                                                                                                       |
| ---------------------------------------------------------------------------------- | --------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| —                                                                                  | SECURITY                    | —                                                                                                                                         | a security record held until its fix lands                                                                                                                                                  |
| KBP read: lower RO handle, no upper node; copy-up metadata from lower              | DIFFERS                     | FsKit:68-72,77; Core:26-31,35-38 / vfs.rs:9378-9402, 2878-2886; AgentHarborFsVolume.swift:204-255                                         | `issues/2026-12-10-a-read-only-open-of-a-lower-only-file-through-a-branch-copies-it-up-into-the-branch-and-re-owns-it-to-the-reader.org`                                                    |
| propagate case-insensitive-preserving policy                                       | DIFFERS                     | FsKit:18,79-81 / AgentHarborFsVolume.swift:599-626; `c_api.rs:157`                                                                        | `issues/2026-12-10-the-fskit-volume-never-declares-its-case-format-so-it-advertises-a-case-sensitive-volume-over-a-case-insensitive-core.org`                                               |
| names / symlink targets stay bytes; refused target → EINVAL                        | DIFFERS                     | FsKit:82 / AgentHarborFsVolume.swift:1137-1142 (readlink decodes), 1272 (`contents.string ?? ""`), 1165 (createItem decodes the new path) | DUP: milestones/AgentHarborFS/AgentHarborFS.review.status.md M-Review.1 (open; its explicit item names only the symlink half — createItem/mkdir/mknod still go through `String(decoding:)`) |
| caller identity from `FSAuditToken`, EPERM when absent, identity-only registration | DIFFERS (security-relevant) | FsKit:84-89 / AgentHarborFsVolume.swift:488-570                                                                                           | DUP: milestones/AgentHarborFS/AgentHarborFS.review.status.md M-Review.7 (open)                                                                                                              |
| core "configured from adapter settings"                                            | UNSPECIFIED                 | FsKit:17 / AgentHarborFSBridge.c:42-49 (`max_open_handles` 1024, enforced; `max_branches/snapshots` 10, not enforced)                     | not filed: 1024 core handles per volume vs the core default 65536; reachability needs a macOS build workload                                                                                |
| `activate` builds root from `getattr("/")`                                         | DIFFERS (minor)             | FsKit:35-36 / AgentHarborFsVolume.swift:717-720 (fixed root item)                                                                         | not filed                                                                                                                                                                                   |

Counts: impl 17 / differs 5 / missing 0 / unspec 1 / contradicts 0 (DUP rows included in differs: 2).

Not checked: anything at runtime (needs macOS 15.4+ with the extension); FSKit's actual
`caseFormat` default (taken from the SDK enum order); kernel-offloaded I/O path.

### specs/AgentHarborFS/FsKit-Resource-Management.md

Checked: `crates/agentharborfs/src/modes/fskit.rs` (teardown, Drop guard, tempdir prefix,
escalation), `scripts/reset-fskitd.sh`, `cleanup-test-filesystems.sh`,
`cleanup-leaked-fskit-attachments.sh`, `detach-cache-image-attachments.sh`,
`restart-fskitd.sh`, `test-filesystems-config.sh`, `create-test-filesystems.sh`,
`crates/ah-fs-snapshots/src/fskit_mount_paths.rs` and `discover_existing_fskit_mount`, the
`Justfile` recipes, the daemon's `ResetFskit` / `RecoverAgentHarborFsWedge`, `ah system`.

| Requirement                                                                               | Class                                               | Where (spec:line / code:line)                                                                                                                                                          | Issue                                                                                                                                             |
| ----------------------------------------------------------------------------------------- | --------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| clean-umount-only teardown; children before parents; no kickstart; no reboot instructions | DIFFERS                                             | FRM:35-57,77-80,113-125,191 / cleanup-test-filesystems.sh:59-109; cleanup-leaked-fskit-attachments.sh:97-107,153-162; detach-cache-image-attachments.sh:91-104; modes/fskit.rs:209-227 | `issues/2026-12-10-fskit-cleanup-paths-still-force-unmount-or-force-detach-a-live-fskit-mount-and-tell-the-operator-to-reboot.org`                |
| § 3.5 daemon integration "(planned)"; § 4 operator surface                                | DIFFERS (doc: built) + UNSPECIFIED (wedge recovery) | FRM:194-214 / operations.rs:5379-5527; system.rs:146-158; modes/fskit.rs:668-699                                                                                                       | `issues/2026-12-10-fskit-resource-management-still-calls-the-built-daemon-fskitd-reset-planned-and-does-not-specify-the-built-wedge-recovery.org` |
| pointer resolution "→ nothing" when no legacy mount                                       | DIFFERS (minor)                                     | FRM:154-158 / test-filesystems-config.sh:193-203 (falls back to the legacy path unconditionally)                                                                                       | not filed: intentional backward compatibility, documented in the script                                                                           |

Counts: impl 12 / differs 2 / missing 0 / unspec 1 / contradicts 0.

Not checked: assumptions A1-A7 (empirical macOS behaviour); the scripts on a real host.

### specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md

Checked: `crates/agentharborfs-winfsp-host/src/main.rs` (VolumeParams, interface methods
present/absent, `get_volume_info`/`store_volume_space`, `set_volume_label`, security,
`read_directory` dot entries, exit code 17, nonce, `get_client_pid`, host config),
`crates/ah-fs-snapshots/src/winfsp_host.rs` (`judge_readiness`, `MountPointInUse`, Z..D order,
`BCryptGenRandom`, the named regression tests). The dated NT-semantics paragraphs were checked
for presence of the named functions and tests only.

| Requirement                                                   | Class                                             | Where (spec:line / code:line)                                 | Issue                                                                                                                                     |
| ------------------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| GetStreamInfo / ADS vs "no GetStreamInfo, stream always None" | CONTRADICTS                                       | WinFsp:37 vs 119-120, 143-145 / main.rs:2504, 6276-6285, 5691 | `issues/2026-12-10-the-winfsp-adapter-spec-maps-streams-locks-and-caller-identity-that-its-own-text-and-the-adapter-say-do-not-exist.org` |
| lock mapping vs "only interface operations listed"            | CONTRADICTS                                       | WinFsp:32 vs 141                                              | same draft                                                                                                                                |
| EA mapping vs "EAs not supported"                             | CONTRADICTS                                       | WinFsp:135-136 vs 65                                          | same draft                                                                                                                                |
| caller identity for permission checks                         | DIFFERS                                           | WinFsp:171-174 / main.rs:2357-2360 (host pid, uid 0)          | same draft                                                                                                                                |
| per-branch drive letters / junctions                          | CONTRADICTS (vs Per-process-FS-mounts.md:141-143) | WinFsp:176-180                                                | same draft                                                                                                                                |
| a `name:stream` open                                          | UNSPECIFIED                                       | no stream parsing in the adapter                              | not filed: needs Windows to see what WinFsp hands the adapter                                                                             |

Counts: impl 22 / differs 1 / missing 0 / unspec 1 / contradicts 4.

Not checked: every dated NT behaviour (delete dispositions, reparse, overwrite, share modes)
at runtime — needs Windows with WinFsp.

### specs/AgentHarborFS/macOS-FS-Hooks.md

Checked: the `stackable_hooks::hook!` list in `crates/agentharborfs-interpose-shim/src/unix/mod.rs`
against sections A-I, the `$`-variant handling, F_GETPATH, the stackable-hooks dyld macro.

| Requirement                                           | Class                         | Where (spec:line / code:line)                                                                                                                           | Issue                                                                                                                      |
| ----------------------------------------------------- | ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| interpose base symbol and `$INODE64` alias            | MISSING (milestone says done) | macOS-FS-Hooks:11 / unix/mod.rs:7308-7309; `dyld_insert_libraries.rs:985-987`                                                                           | `issues/2026-12-10-the-macos-interpose-shim-hooks-no-inode64-variant-and-none-of-scandir-mkstemps-mkdtemp-and-tmpfile.org` |
| must-hook `scandir`, `mkstemps`, `mkdtemp`, `tmpfile` | MISSING                       | macOS-FS-Hooks:17-19,23 / no hooks                                                                                                                      | same draft                                                                                                                 |
| "no hook on read/write/mmap"                          | UNSPECIFIED                   | macOS-FS-Hooks:7,93 / unix/mod.rs:10995-11030 (read/write/pread/... hooked for daemon-held "remote" handles; forwarded fds pass through after a lookup) | not filed: an extension for remote FS views, not a correctness defect                                                      |

Counts: impl 60 hooked symbols across A-I (A 6/9, B 7/8, C-G and I complete) / differs 0 / missing 2 / unspec 1 / contradicts 0.

Not checked: runtime coverage on x86_64 or arm64 macOS; whether dyld redirects libSystem-internal
calls on current macOS (stated from dyld's documented per-image binding).

### specs/AgentHarborFS/Windows-FS-Hooks.md

Checked: every `hook!` in `crates/agentharborfs-interpose-shim/src/windows/*.rs` against A-L;
delete-on-close and `Request::RmdirCheck` handling.

| Requirement                                                                  | Class   | Where (spec:line / code:line)              | Issue                    |
| ---------------------------------------------------------------------------- | ------- | ------------------------------------------ | ------------------------ |
| E (security), F (change notifications) — "Recommended"; I (EAs) — "Optional" | MISSING | Windows-FS-Hooks:62-72,88-91 / none hooked | not filed: not must-hook |
| G optional `GetLongPathNameW` / `GetShortPathNameW`                          | MISSING | :79                                        | not filed: optional      |

Counts: impl 40 (all must-hook entries of A-D and G, delete-on-close, RmdirCheck) / differs 0 / missing 2 / unspec 0 / contradicts 0.

Not checked: the CLI help-text claim (:13); share-flag propagation at runtime.

### specs/AgentHarborFS/Retarget-Behavior-Linux.md and Retarget-Behavior-Windows.md

Checked: `tests/ide-e2e/retarget-probe/` (matrices, blocked report fields), the REST handler
and its tests, `crates/ah-rest-server/src/editor_retarget.rs`, Editor-Support milestones/specs.

| Requirement                                                                            | Class                                                    | Where (spec:line / code:line)                                | Issue                                                                                                                                   |
| -------------------------------------------------------------------------------------- | -------------------------------------------------------- | ------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------- |
| REST prototype probe-gated by `AH_ENABLE_*_SANDBOX_RETARGET` (manifest-only / blocked) | CONTRADICTS (vs Editor-Support.md:54,82-93 and the code) | Linux:21-26, Windows:25-29 / `editor_support.rs:38,152-160`  | `issues/2026-12-10-the-retarget-behavior-reports-still-describe-a-live-probe-gated-rest-retarget-prototype-that-was-retired-in-may.org` |
| "To complete M34/M35" CI and packaging requirements                                    | CONTRADICTS (milestones superseded)                      | Linux:71-85, Windows:71-90 / Editor-Support.milestones.org:5 | same draft                                                                                                                              |

Counts (each spec): impl 3 (probe crate, blocked matrices, null timing) / differs 0 / missing 0 / unspec 0 / contradicts 2.

Not checked: privileged-runner behaviour (moot: feature retired).

### specs/AgentHarborFS/Cygwin-Binary-Rebasing.md

Checked: the correction's three proofs against the tree (`spawn_host_isolated`/`CreateProcessW`,
the env knobs and unchanged defaults, the rewritten `VolumeParams` comment, `resume_hook.rs`,
`agentharborfs_windows_mode`), `scripts/winfsp-rebaseall.bat` (+ kill-scope ps1, `/y`, dash,
exit codes), `scripts/winfsp-rebase-check.sh` (od, range, exit codes), the `just` recipes,
`bench/ah_bench.py`, the e2e test.

| Requirement                                                            | Class                                             | Where (spec:line / code:line)                                                                                                                | Issue                                                                                                                                                  |
| ---------------------------------------------------------------------- | ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| superseded mechanism retained in only two places                       | CONTRADICTS                                       | Cygwin:76-80,176-178,186-188 / winfsp-rebase-check.sh:5-8,111; winfsp-rebaseall.bat:5-9; Justfile:10458-10460; `winfsp_cygwin_fork.rs:24-55` | `issues/2026-12-10-cygwin-binary-rebasing-still-asserts-the-mechanism-its-own-correction-disproves-and-describes-a-bench-gate-that-does-not-exist.org` |
| per-process device map "once implemented" / tracked in the WinFsp spec | CONTRADICTS (vs Per-process-FS-mounts.md:141-143) | Cygwin:17-20,262-281                                                                                                                         | same draft                                                                                                                                             |
| `just winfsp-rebase-check` gates the bench pre-flight                  | MISSING                                           | Cygwin:274-278 / bench/ (no rebase check)                                                                                                    | same draft                                                                                                                                             |

Counts: impl 10 / differs 0 / missing 1 / unspec 0 / contradicts 2.

Not checked: anything on Windows (the discriminating experiment has no recorded run).

Out of scope: `specs/AgentHarborFS/CodeReview/AgentHarborFS-review-0.md` says of itself
"Not a specification" (an external FSKit review; its follow-ups are in
`milestones/AgentHarborFS/AgentHarborFS.review.status.md`), and
`pjdfstest.baseline.json` is a test data file.

Not checked: behaviour on a running Windows or macOS host; the bound-channel rules
beyond reading the gate (the spec cites `crates/agentharborfs-daemon/tests/bound_connections.rs`).
