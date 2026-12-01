# Sandbox Path-Class Enforcement Coverage Audit (2026-07)

Milestone **M1** of `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`.
Scope: enumerate every VFS / WinFsp / interpose entry point that touches
policy, decide whether it consults `classify_path`, cross-reference the
§5.2 categories, and hand M2-M5 a concrete edit list.

## 1. Executive summary

- Enforcement is _plumbed_: `PathPolicyConfig` (serde),
  `PathPolicyBuilder` folds `--mount-rw`/`--overlay`/`--blacklist` into
  it, `branch_create_from_snapshot_with_policy` stores it on the branch,
  `classify_path` reads it via `branch_path_policy`.
- Every `classify_path` call in `vfs.rs` is gated by
  `if self.config.interpose.enabled`. In WinFsp mode
  (`--fs-snapshots agentharborfs`, the mode the failing tests use)
  interpose is off, so classification is never invoked.
- No WinFsp entry point in `crates/agentharborfs-winfsp-host/src/main.rs`
  calls `classify_path`. The branch policy is stored but not consulted
  on that code path.
- `--overlay` aliases to `workspace_roots`
  (`path_policy_builder.rs:127`). No `PathCategory::OverlayBackedCache`
  variant exists; overlay paths behave as full CoW workspace roots,
  not spec §5.2 overlay caches.
- The `drive_wide_default_deny_*` failure is not a missing
  `classify_path` call — it is a missing interception surface: the
  WinFsp mount covers one drive, so `touch C:\Users\…\escaped.txt`
  bypasses WinFsp and the shim entirely and lands on host NTFS.
  Only M5 can close it.

## 2. §5.2 class → code mapping

| §5.2 class              | `PathPolicyConfig` field                      | `PathCategory` variant                                      | Enforcement present today                                                                                      | Gap                                                               |
| ----------------------- | --------------------------------------------- | ----------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| Workspace               | `workspace_roots`                             | `Workspace`                                                 | interpose-only (`vfs.rs:2128-2144`); WinFsp routes via mount → `WorkspacePath`                                 | none critical                                                     |
| Overlay-backed cache    | _(none — collapsed into `workspace_roots`)_   | _(missing — no variant)_                                    | none                                                                                                           | **M2 must add variant + config field + classifier arm + VFS arm** |
| Read-only passthrough   | _(default)_ `default_outside_policy=ReadOnly` | `ReadOnlyPassthrough`                                       | write-deny only on interpose write paths (`vfs.rs:7196,8264,8529,9808`); no WinFsp or handle-based enforcement | **M4**                                                            |
| Persistent carve-out    | `writable_carveouts`                          | `WritableCarveout`                                          | interpose write paths passthrough to host (`vfs.rs:7028,8187,8532,9811`); WinFsp: N/A (outside mount)          | none for current-scope; still absent from WinFsp path             |
| Blacklisted             | `blacklisted_paths`                           | `Blacklisted`                                               | interpose read + write paths (`vfs.rs:8186,8528,8897,9807,10325,10548`); NOT in WinFsp adapter                 | **M3**                                                            |
| Drive-wide default-deny | `default_outside_policy=Deny`                 | _(no variant — reused as `ReadOnlyPassthrough` write-deny)_ | none — nothing gates writes to arbitrary `C:\…` in WinFsp mode                                                 | **M5**                                                            |

## 3. Enforcement-point inventory

### 3a. `crates/agentharborfs-core/src/vfs.rs`

`classify_path` call sites (all `interpose.enabled`-gated unless noted).
For each, "Blacklisted → AccessDenied" and Workspace falls through to
normal VFS handling. Only the differing arms are called out.

| Entry point               | file:line | ROPassthrough                      | Carveout     |
| ------------------------- | --------- | ---------------------------------- | ------------ |
| `fd_open` (Unix)          | 7004      | write→ReadOnlyFs, read→host open   | host open    |
| `fd_open_windows_resolve` | 7168      | write→ReadOnlyFs, else passthrough | host path    |
| `mkdir`                   | 8185      | AccessDenied\*                     | host mkdir   |
| `rmdir`                   | 8527      | AccessDenied                       | host rmdir   |
| `opendir`                 | 8894      | host readdir                       | host readdir |
| `unlink`                  | 9806      | AccessDenied                       | host unlink  |
| `stat`                    | 10322     | host stat                          | host stat    |
| `lstat`                   | 10545     | host stat                          | host stat    |

\* on existing entry, surfaces `AlreadyExists` / `NotADirectory` first
(`vfs.rs:8264-8291`).

**Missing `classify_path` (branch-scoped, used by WinFsp):**
`getattr_in_branch` (`vfs.rs:2984`), `create_in_branch` (`5670`),
`open_in_branch` (`5846`), `mkdir_in_branch` (`8445`),
`rmdir_in_branch` (`12155`), `unlink_in_branch` (`12190`),
`rename_in_branch` (`12246`), `set_times_in_branch` (`12382`),
`opendir_in_branch` (`12682`). All of these are M3/M4 edit sites.

Handle-based `read` / `write` are out of scope: the handle already
carries the node identity from `open`, so gating must happen at open.

### 3b. `crates/agentharborfs-winfsp-host/src/main.rs`

Every WinFsp entry point resolves the virtual path via
`resolve_winfsp_path` (`main.rs:157`) then dispatches on
`BranchPath` / `WorkspacePath` into `FsCore::*_in_branch`.
**None call `classify_path`.**

Read-side (M3 must add blacklist check):
`get_security_by_name` (`838`), `open` (`899`),
`get_file_info` (`1176`), `read_directory` (`1260`),
`get_dir_info_by_name` (`1478`).

Write-side (M4 must add ROPassthrough deny):
`create` (`1028`), `cleanup` (`1107`), `close` (`1115`),
`set_delete` (`1305`), `set_file_size` (`1319`),
`set_basic_info` (`1349`), `rename` (`1447`).

Handle-based `read` (`1226`) and `write` (`1241`) rely on open-time
gating.

`set_security` (`1596`) is `STATUS_NOT_SUPPORTED`; `get_security`
(`1588`) returns empty SD. No changes needed.

Non-branch/non-workspace paths already return `STATUS_ACCESS_DENIED`
at `create` (`1103`) and cross-branch/cross-workspace at `rename`
(`1474`). These do not exercise §5.2 classes — they cover
`resolve_winfsp_path` variants that have no per-entry policy meaning.

### 3c. Interpose shim (`crates/agentharborfs-interpose-shim/src/windows/`)

Every Win32 and NT hook uses the same filter:
`should_skip_path` → `workspace_absolute` (`mod.rs:501`). If the path
is outside the workspace root, the hook **calls `call_next!` on the
real ntdll/kernel32 API without classification**. The daemon (and its
`classify_path`) never sees outside-workspace paths.

Hooks that follow this pattern (all pass through on out-of-workspace):

- `CreateFileW/A` and `CreateFile2` (`hooks.rs:906,961,1013`)
- `GetFileAttributes[Ex]W`, `DeleteFileW`, `CreateDirectoryW`,
  `MoveFileW`/`MoveFileExW` (`hooks.rs:1056,~1140,~1250,~1340,~1460`)
- MSVCRT `open`/`_wopen`/`_mkdir`/`_wmkdir` (`hooks.rs:824-887`)
- `NtCreateFile` (`nt_hooks.rs:545,587-598`),
  `NtOpenFile` (`nt_hooks.rs:612`),
  `NtQueryAttributesFile` (`nt_hooks.rs:728`),
  `NtQueryFullAttributesFile` (`nt_hooks.rs:766`),
  `NtSetInformationFile` (`nt_hooks.rs:939`),
  `NtQueryInformationFile` (`nt_hooks.rs:1173`),
  `NtQueryDirectoryFile[Ex]` (`nt_hooks.rs:1884,1927`).

The milestones-file intro says _"the shim's `NtCreateFile` hook
consults `classify_path`"_ — that is not correct for the current tree.
Shim + daemon see only workspace paths; outside-workspace paths bypass
classification entirely.

### 3d. Handle-based operations

`read`/`write` at the FsCore level operate on `HandleId`, not on paths.
Blacklist / ROPassthrough enforcement must therefore reject at _open_ /
_create_: once the handle is issued, no VFS entry point re-checks the
path. This aligns with M3/M4 focusing on the create/open sites.

## 4. Trace: `drive_wide_default_deny_blocks_writes_outside_workspace`

Test (`crates/ah-cli/tests/sandbox_path_classes.rs:491-516`) runs
`ah agent sandbox --fs-snapshots agentharborfs -- bash -c "touch $ESCAPE/escaped.txt"`.
`$ESCAPE` is a `tempfile::tempdir()` outside the workspace.

Flow with the current tree:

1. `ah-cli` builds `PathPolicyConfig` via
   `PathPolicyBuilder::new().workspace(workspace)` — no explicit
   flags (`sandbox.rs:689-701`).
2. WinFsp mode: the provider mounts AgentHarborFS at a virtual drive
   letter backed by the workspace branch.
3. bash calls `NtCreateFile` on `C:\Users\…\escaped.txt`.
4. The target is on a different drive from the WinFsp mount. No
   AgentHarborFS component is in the IO path; the syscall reaches real
   NTFS unchanged.
5. `WRITE_OK:` is emitted; the test asserts `WRITE_DENIED:` and fails.

**There is no point in the current tree where a `classify_path` call
could flip the outcome** — no code between bash and NTFS sees the
syscall. M5 must introduce the interception surface:

- (a) Install the interpose shim in WinFsp mode too and let its
  `NtCreateFile` hook (`nt_hooks.rs:545`) classify every path (not
  just workspace-relative ones); reject when
  `default_outside_policy == Deny`.
- (b) Install a per-process DOS device map on the suspended child
  (`NtSetInformationProcess(ProcessDeviceMap, …)`) that only exposes
  the workspace drive; kernel resolution then fails with
  `STATUS_OBJECT_PATH_NOT_FOUND` before any user-mode code runs.

`classify_path` is the decision function; the missing piece is the
interception surface.

## 5. M2-M5 edit-site checklist

### M2 — `--overlay` → `PathCategory::OverlayBackedCache`

- `crates/agentharborfs-core/src/config.rs:394-410` — add
  `overlay_paths: Vec<PathBuf>` field to `PathPolicyConfig`.
- `crates/agentharborfs-core/src/vfs.rs:362-373` — add
  `PathCategory::OverlayBackedCache` variant.
- `crates/agentharborfs-core/src/vfs.rs:2069-2156` — extend `classify_path`
  with an `OverlayBackedCache` arm after workspace_roots and before
  writable_carveouts (first match wins: blacklist, workspace, overlay
  cache, carve-out, read-only passthrough). Update the doc comment (2054-2068).
- `crates/agentharborfs-core/src/vfs.rs:8186,8264,8528,8900,8897,9807,10325,10548`
  — every existing `PathCategory` match needs an `OverlayBackedCache`
  arm. Rust's exhaustiveness check will surface each site; do NOT add
  `_ => …` fallbacks per the milestones-file rule.
- `crates/ah-sandbox/src/path_policy_builder.rs:120-151` — stop
  merging `overlays` into `workspace_roots`; forward them to the new
  `overlay_paths` field. Update the doc-table (lines 14-24).
- `crates/agentharborfs-winfsp-host/src/main.rs:546-560` — the branch_create
  RPC already deserializes `PathPolicyConfig` from JSON; no change
  needed, but verify by round-trip.
- `crates/ah-cli/tests/sandbox_path_classes.rs:339-376` — no test
  changes; the assertions should already be satisfied once enforcement
  arrives.

### M3 — Blacklist read-time enforcement in every WinFsp read path

- `crates/agentharborfs-winfsp-host/src/main.rs:838` (`get_security_by_name`)
  — classify the resolved path; on `Blacklisted` return
  `FspError::NTSTATUS(STATUS_ACCESS_DENIED)`.
- `crates/agentharborfs-winfsp-host/src/main.rs:899` (`open`) — classify
  before `open_in_branch` / `opendir_in_branch`.
- `crates/agentharborfs-winfsp-host/src/main.rs:1176` (`get_file_info`) —
  classify before `getattr[_in_branch]`.
- `crates/agentharborfs-winfsp-host/src/main.rs:1260` (`read_directory`) —
  classify the directory's own path (enumeration of a blacklisted
  directory must fail) and, for enumeration results, filter out
  blacklisted children.
- `crates/agentharborfs-winfsp-host/src/main.rs:1478`
  (`get_dir_info_by_name`) — classify the resolved path.
- `crates/agentharborfs-core/src/vfs.rs:5846` (`open_in_branch`) — mirror
  the interpose-mode blacklist check unconditionally (drop the
  `interpose.enabled` guard for the blacklist arm, keep it for the
  carveout/ROPassthrough arms since those change semantics).
- `crates/agentharborfs-core/src/vfs.rs:12682` (`opendir_in_branch`) — same.
- `crates/agentharborfs-core/src/vfs.rs:2984` (`getattr_in_branch`) — same.

### M4 — Outside-workspace write-deny in every WinFsp write path

- `crates/agentharborfs-winfsp-host/src/main.rs:1028` (`create`) — classify;
  on `ReadOnlyPassthrough`/`Blacklisted` return `STATUS_ACCESS_DENIED`
  before `create_in_branch`.
- `crates/agentharborfs-winfsp-host/src/main.rs:1241` (`write`) — either
  gate at open (preferred) via `open_in_branch`, or refetch classify
  from `context.path` here.
- `crates/agentharborfs-winfsp-host/src/main.rs:1305,1319,1349,1447`
  (`set_delete`, `set_file_size`, `set_basic_info`, `rename`) —
  classify and reject on ROPassthrough.
- `crates/agentharborfs-core/src/vfs.rs:5670` (`create_in_branch`) — hoist
  the classify arm from the interpose `fd_open` (7000-7118) so
  WinFsp gets identical semantics.
- `crates/agentharborfs-core/src/vfs.rs:12246` (`rename_in_branch`) — classify
  both `old` and `new`; reject if either is Blacklisted or ROPassthrough.
- `crates/agentharborfs-core/src/vfs.rs:12382` (`set_times_in_branch`) — classify.
- `crates/agentharborfs-core/src/vfs.rs:8445` (`mkdir_in_branch`), `12155`
  (`rmdir_in_branch`), `12190` (`unlink_in_branch`) — classify.

### M5 — Drive-wide default-deny

Design choice recorded here (per the milestone brief); implementation
lands in a new module or in the shim:

- Option A (kernel-level): new
  `crates/ah-sandbox-windows/src/device_map.rs` — call
  `NtSetInformationProcess(ProcessDeviceMap, …)` on the suspended
  sandbox process. Bind only the workspace's drive letter.
- Option B (VFS-layer): reuse the interpose shim in WinFsp mode too;
  wire its `NtCreateFile`/`NtOpenFile`/`NtSetInformationFile` hooks
  (`nt_hooks.rs:545,612,939`) to call `classify_path` on every path,
  not only workspace paths. Requires extending `workspace_absolute`
  (`mod.rs:501`) or bypassing it entirely.
- Path normalization for either option:
  `crates/agentharborfs-interpose-shim/src/windows/mod.rs:520-560` already
  handles drive-relative / UNC / `\\?\` / device paths — reuse.
- Test target: `sandbox_path_classes.rs:491-516`.

## 6. Notes / unknowns

- Whether the WinFsp adapter ever sees `\\?\Volume{…}` / long paths
  is not verified from source; runtime probe recommended in M3.
- `set_security` (`main.rs:1596`) is a hard `STATUS_NOT_SUPPORTED`;
  no policy check needed unless a future test asserts write-denial
  through it.
- `flush` / `close` need no classification (handle already validated
  at open).
- Simultaneous interpose + WinFsp mode (M5 Option B) is not attempted
  anywhere today; feasibility unknown, needs runtime probe.
