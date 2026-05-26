# AgentFS Windows Interpose Parity — Implementation Plan

**Status:** Plan. No code lands as part of this document.

## Why this plan exists

A 2026-05 audit (driven by a real-world bench failure where
`ah agent sandbox --fs-snapshots agentfs-interpose -- bash -c 'touch
_leaked.txt'` leaked the file straight to the host NTFS) found that the
AgentFS interpose shim on Windows is materially smaller than its
macOS/Linux counterpart:

- **macOS/Linux** shim hooks ~95 libc filesystem functions and forwards
  ~70 distinct request variants to the AgentFS daemon. The daemon does
  CoW upperization and hands back a real OS file descriptor via
  `SCM_RIGHTS`. File I/O after open is native (no per-syscall daemon
  RTT).
- **Windows** shim hooks 5 functions today
  (`GetFileAttributesExW`, `DeleteFileW`, `RemoveDirectoryW`,
  `CreateDirectoryW`, `MoveFileExW`). The critical `CreateFileW` hook
  is a deliberate pass-through stub
  (`crates/agentfs-interpose-shim/src/windows/hooks.rs:137-159`) with
  the comment _"FD forwarding is Unix-only. We pass through to the
  real CreateFileW."_ — so every open issued by a sandboxed process
  bypasses AgentFS entirely and reaches the host filesystem.

The bench's CLI-level integration test
(`crates/ah-cli/tests/sandbox_workspace_agentfs_windows.rs`) now fails
with a clear "ISOLATION VIOLATION" message until this gap is closed.

This document specifies the minimum implementation to bring the
Windows shim to **functional** parity — i.e. `ah agent sandbox`
processes on Windows see the same write-isolation, snapshot, and CoW
semantics they get on macOS/Linux. It is intentionally NOT a full
port of the Unix architecture: Windows has primitives (`WinFsp`,
drive substitution) that let us reach the same semantics with a
much smaller hook surface than the Unix `SCM_RIGHTS` design.

## Architectural choice — and why

Two viable approaches surfaced during the audit:

| Approach | Hooks needed | Daemon-side work | I/O hot path |
| --- | --- | --- | --- |
| (A) Path-rewrite to the AgentFS WinFsp mount, leveraging the existing lower-layer-over-host-fs overlay | ~8 Win32 path-accepting APIs | None — daemon handlers already exist | Native (kernel → WinFsp → AgentFS overlay → host fs) |
| (B) Daemon-forward, mirror Unix `FdOpen` semantics on Windows via `DuplicateHandle` | ~95 functions, plus protocol additions | New Windows-handle-marshaling protocol; daemon-side `OpenProcess` + `DuplicateHandle` dance | Hot path goes via daemon RTT for read/write/seek |

**Recommendation: Approach A.**

Approach A is dramatically smaller, leverages infrastructure that is
already in place on Windows (and not in place on Unix), and aligns
with the AgentFS spec's stated WinFsp adapter design:
`AgentFS-WinFsp-Adapter.md` documents a `branches/<id>/...` layout
served via a WinFsp mount, and `Local-Sandboxing-on-Windows.md` §1
Mode A explicitly says _"Drive substitution maps a virtual drive
letter to the AgentFS overlay branch, and the shim rewrites all
covered path operations to that overlay drive."_

The Unix architecture exists because Unix has no in-tree filesystem
that can serve a CoW overlay over arbitrary host paths the way WinFsp
does. On Windows, doing what the Unix shim does would be a step
**backwards**: it would re-implement WinFsp's job inside the daemon
and pay a per-syscall RTT for it.

Approach B is documented for completeness as the alternative for
hypothetical future Windows configurations where WinFsp is not
available, but the rest of this document plans approach A.

## Infrastructure that is already in place

These pieces of the puzzle exist today and require **no changes** for
approach A:

- **AgentFS WinFsp adapter with lower-layer overlay.**
  `crates/agentfs/src/modes/winfsp.rs:157-169` wires an
  `OverlayConfig` whose `lower_root` points at the host filesystem
  base directory. `crates/agentfs-core/src/overlay.rs:233`
  (`create_lower_fs`) constructs a `HostLowerFs` that resolves
  unmodified paths to the real host filesystem. So an open for
  `Z:\branches\<id>\D\code\foo` falls through to `D:\code\foo` on
  the host until a write upperizes it into the branch.
- **Daemon-side handlers for stat/unlink/mkdir/rmdir/rename.**
  `crates/agentfs-daemon/src/daemon.rs:2652`/3021/3091/3073/3154
  already dispatch these requests through `FsCore`. The existing
  Windows shim already drives them.
- **Drive substitution at sandbox launch.**
  `crates/ah-sandbox-windows/src/launcher.rs:103-111` picks an
  unused drive letter, substs it to
  `{winfsp_drive}\branches\{branch_id}`, and exposes the resulting
  letter to the sandboxed child via the `AH_SANDBOX_OVERLAY_DRIVE`
  env var (`launcher.rs:173-174`).
- **Detours DLL injection.** Wired up in this session's commit
  `45f4d66cf` — `ah-sandbox-windows::run_in_job_object_with_dlls`
  now uses `DetourCreateProcessWithDllsW` when an interpose DLL is
  passed in, and `ah-cli::sandbox.rs` passes the AgentFS shim DLL
  when `--fs-snapshots agentfs[-interpose]` is active.
- **Path-relativization helper.**
  `crates/agentfs-interpose-shim/src/windows/mod.rs:89` already
  resolves long names (via `GetLongPathNameW`, line 119) and is
  ready to feed canonical absolute paths to a rewrite step.

## What's missing

### A1. Sandbox launch wiring

Today `ah agent sandbox --fs-snapshots agentfs-interpose` on Windows
takes the `ah-cli/src/sandbox.rs:1548` path which calls
`run_in_job_object_with_dlls` but **does not** create the drive
substitution. The launcher path that does drive subst
(`SandboxSession::setup` in `ah-sandbox-windows/src/launcher.rs:93`)
is reachable from `ah agent start` but not from `ah agent sandbox`.

**Required change:** `ah-cli/src/sandbox.rs` Windows branch (line
~1548) must, when AgentFS is the active provider, call
`SandboxSession::setup` to create the drive subst, OR replicate
its drive-subst logic inline. The child process must receive
`AH_SANDBOX_OVERLAY_DRIVE` and a usable workspace cwd that points
through that drive letter.

This is the **enabler** for the rest of the plan: without a drive
mapping, the shim's path rewriting has nothing to translate into.

### A2. Path-rewrite hook in the shim

The Windows shim's `CreateFileW` hook
(`crates/agentfs-interpose-shim/src/windows/hooks.rs:137-159`) is
the central change. Replace the pass-through with:

1. Read the absolute path via `wide_to_string` + `GetLongPathNameW`
   (existing helpers in `windows/mod.rs:89-148`).
2. If the path resolves under the *host* drive letter that the
   sandbox is overlaying (e.g., `D:\…` when the sandboxed process'
   normal workspace lives on `D:`), rewrite the drive letter to the
   subst drive from `AH_SANDBOX_OVERLAY_DRIVE` (e.g., `S:\…`). Paths
   outside the overlaid scope pass through unchanged.
3. Call the real `CreateFileW` with the rewritten path.

The shim should **not** call the AgentFS daemon for `CreateFileW`.
The kernel's WinFsp driver receives the open for `S:\…` and routes
it through the AgentFS adapter, which applies eager upperization
and CoW automatically per
`agentfs-core/src/vfs.rs:4691` (`eager_upperize_for_write`).

### A3. Companion path-rewrite hooks

The following Win32 APIs accept a path and must receive the same
rewrite as `CreateFileW`. Each is a small variant of A2; the
rewrite logic should live in a single `rewrite_path` helper that
each hook calls.

| API | File:line target in hooks.rs (insertion) | Notes |
| --- | --- | --- |
| `CreateFileA` (ANSI) | after current `CreateFileW` block (line 160) | Convert ANSI → WCHAR, rewrite, call real `CreateFileA` |
| `CreateFile2` (Win8+) | same area | Modern variant used by some C runtimes |
| `ReplaceFileW` | same area | Atomic replace — both source and dest must be rewritten |
| `OpenFileW` (legacy) | same area | Lower priority; few callers |
| `FindFirstFileW`, `FindFirstFileExW` | new section before existing delete hook | Directory enumeration — rewrite the search pattern's path component |
| `SetFileAttributesW` | new section | Path argument — needs rewrite |
| `GetFileAttributesW` | new section | Plain variant (not Ex); some callers use it instead of the Ex variant the shim already hooks |
| `SetFileTime` | new section (operates on HANDLE, so the rewrite already happened at open time — no path hook needed; included here only to confirm no work is needed) | NO-OP: takes a HANDLE, not a path |

### A4. Fix the existing hooks to rewrite paths

The five existing hooks (`DeleteFileW`, `RemoveDirectoryW`,
`CreateDirectoryW`, `MoveFileExW`, `GetFileAttributesExW`) currently
forward to the daemon AND ALSO call the real Win32 API with the
original (un-rewritten) path. After A1 lands, that "call the real
API" step is the leak — it operates on the host filesystem, not on
the AgentFS branch.

**Required:** in each existing hook, the real-API call must use the
rewritten path. The daemon forwarding (for snapshot/branch
metadata bookkeeping) stays.

### A5. NT-API variants

Some C runtimes (notably MSYS2 / Cygwin bash and the Go stdlib)
bypass Win32 and call the NT API directly. To handle them:

| API | Status | Required hook |
| --- | --- | --- |
| `NtCreateFile` | Not hooked today | Hook + path rewrite (paths are `\??\D:\…` form, need to handle the `\??\` prefix) |
| `NtOpenFile` | Not hooked today | Same shape as `NtCreateFile` |
| `NtQueryDirectoryFile` | Not hooked today | Operates on a HANDLE so no path rewrite at call time — but the HANDLE must have been obtained from a rewritten open |
| `NtDeleteFile` | Not hooked today | Path rewrite |

The Cygwin/MSYS2 case is what made the bench-leak bug *visible*:
the test was `touch _leaked.txt` from bash, and bash on Windows is
MSYS2-based. Confirming hooks for the NT API equivalents of every
Win32 hook is necessary for the integration test to pass.

### A6. Skip-list for sandbox-internal paths

Hooks must not rewrite paths that point at the sandbox/daemon's own
infrastructure: the `AGENTFS_CONTROL_PATH` control file, named
pipes (`\\.\pipe\…`), the Detours payload DLL, and the bash
executable's own runtime DLLs (`msys-2.0.dll`, etc.). The skip-list
should be defined in `windows/mod.rs` next to `relativize_path` and
consulted by `rewrite_path`.

## Implementation order

A small change first, large changes after. Each item is
independently verifiable.

1. **A1 (sandbox-launch wiring)** — without this, no path-rewrite
   work matters because there's no subst drive to rewrite TO.
   Outcome: a manual probe
   `ah agent sandbox --fs-snapshots agentfs-interpose -- cmd /c set`
   shows `AH_SANDBOX_OVERLAY_DRIVE=S:` (or equivalent).
2. **A2 (`CreateFileW` rewrite)** — outcome:
   `crates/ah-cli/tests/sandbox_workspace_agentfs_windows.rs ::
   windows_sandbox_agentfs_interpose_does_not_leak_writes` passes.
3. **A3 (companion hooks)** — outcome: same test still passes,
   plus new tests covering `FindFirstFileW`, `SetFileAttributesW`,
   and `ReplaceFileW`. Add the tests in the same file with the
   same shape as the existing two.
4. **A4 (fix existing hooks)** — outcome: a test that does
   `mv foo bar; rm bar` from inside the sandbox leaves no trace
   on the host.
5. **A5 (NT-API variants)** — outcome: the Nim bootstrap bench
   (`just bench-nim`) runs `sandbox-agentfs-interpose` cleanly
   (the workload is all MSYS2 bash + gcc, which use NT APIs
   directly).
6. **A6 (skip-list)** — outcome: regression tests confirm the
   shim's own IPC and the loader's DLL search are unaffected.

## Estimated scope

Approximate cost for a single-developer implementation:

- A1: 100–200 LOC in `ah-cli/src/sandbox.rs`, possibly extracting
  parts of `launcher.rs`. **0.5 day**.
- A2: ~80 LOC of new hook + shared `rewrite_path` helper. **0.5 day**.
- A3: ~200 LOC, mostly hook boilerplate. **1 day**.
- A4: ~50 LOC of edits across 5 existing hooks. **0.25 day**.
- A5: ~250 LOC, NT-API hook shape is more verbose due to
  UNICODE_STRING marshaling. **1 day**.
- A6: ~50 LOC + tests. **0.25 day**.

Total: **~3.5 days** with focused work, against ~600 LOC.

## What this plan deliberately does NOT cover

- `FdOpen`/`SCM_RIGHTS`-equivalent daemon-forward architecture
  (approach B). Could be implemented later as a fallback when
  WinFsp is unavailable, but is not on the critical path.
- Per-snapshot disk accounting (a separate spec topic — relates to
  `AgentFS-Snapshots-and-Branching.md`).
- macOS FSKit / interpose discrepancies — orthogonal cleanup; the
  user's "discrepancies between these two can be corrected as
  well" note is acknowledged but tracked separately, since the
  Unix-side work is largely cleanup, not net-new architecture.

## License

Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
