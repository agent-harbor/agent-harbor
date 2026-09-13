<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Cygwin Binary Rebasing for the AgentHarborFS WinFsp Overlay

**Status:** Provisional. This document describes a _workaround_ needed
on Windows hosts that run benchmarks or production agents under Cygwin
or MSYS2 bash inside the AgentHarborFS WinFsp overlay sandbox. A permanent
fix is tracked in [[AgentHarborFS-WinFsp-Adapter]] under the per-process DOS
device map work — once the sandbox stops forcing bash's children to
run with the overlay as their CWD, this workaround should no longer
be required for the common case.

## Motivation

When the sandbox launches `bash.exe` (Git-for-Windows, MSYS2, or any
other Cygwin-derived shell) inside a WinFsp-overlay branch directory,
the very first `fork()` call in the script — typically a `$(grep …)`
inside a sourced library — fails deterministically with:

```
fork: child <pid> - DLL load failed at <addr>: STATUS_DLL_INIT_FAILED
```

The Windows error code is `0xC0000142` (returned as `0xFFFFFEF4` to
user code). The script exits with a Cygwin-internal signal and the
benchmark phase reports a synthetic non-zero exit before any real
work runs.

## Why Cygwin fork is sensitive to where DLLs land

Cygwin and MSYS2 emulate POSIX `fork()` on top of Win32's
`CreateProcessW` by **replaying the parent's address space in the
child**. The parent first creates the child as a _suspended_ process,
opens a named section object backed by the parent's data segments,
and the child's Cygwin runtime (`msys-2.0.dll`) maps each section at
the _same virtual address_ it had in the parent — heap, stack, BSS,
TLS, and every loaded DLL.

This is only sound if every DLL the parent loaded can also load at
its **preferred ImageBase** in the child. If the OS loader needs to
relocate a DLL in the child (because something else already occupies
the parent's address), the child's view of any pointer recorded in
the parent's snapshot becomes stale, and Cygwin aborts the fork with
`STATUS_DLL_INIT_FAILED`.

The relevant invariant:

> The child's address space at every page touched by the parent must
> be identical to the parent's address space at that page. DLL VAs
> must match for every DLL Cygwin replays via its section snapshot.

## How WinFsp breaks the invariant

The WinFsp file-system driver is in-process: when a Win32 process
opens a file on a WinFsp volume, the driver makes synchronous up-calls
to the user-mode FSP host (`agentharborfs-winfsp-host.exe`). The host
maintains a request queue, a per-IRP buffer pool, and a set of large
ancillary allocations whose effective addresses fall — in practice —
near `0x210000000`, which is exactly the Cygwin factory ImageBase
for `msys-2.0.dll` (`0x210040000`).

The collision is racy but not rare. On a cold WinFsp mount the
overlap is present for ~70 % of bash launches; once a fork happens
inside the overlay (e.g. a sourced `lib-ah-snapshot.sh` issues
`$(uname -s)`), the child's WinFsp-induced allocations push the
loader to relocate `msys-2.0.dll`, the section-replay equality check
fails, and we hit the deterministic crash above.

## What `rebaseall` does

`rebaseall` is a Cygwin/MSYS2 maintenance tool that walks every
`msys-*.dll` and `cyg*-*.dll` in `/usr/bin` and rewrites each DLL's
PE optional-header `ImageBase` field so the resulting set of
preferred addresses is dense, non-overlapping, and starts well above
the range WinFsp uses for its kernel-side allocations.

Concretely, on a stock Git-for-Windows 2.54 install:

| Before                                | After (typical)                       |
| ------------------------------------- | ------------------------------------- |
| `msys-2.0.dll` @ `0x0000000210040000` | `msys-2.0.dll` @ `0x00000004D0000000` |

After rebaseall the loader can map `msys-2.0.dll` at its preferred
base in both the parent and the child of every `fork()`, regardless
of what WinFsp has allocated, so the section-replay invariant holds.

The fix is **deterministic for a given Git Bash install** — once
rebased, the install stays rebased until the user runs `scoop update
git` / `winget upgrade Git.Git` / re-installs Git-for-Windows. Any
package operation that overwrites `msys-2.0.dll` reverts to the
factory ImageBase and the bench will fail again.

## Operator workflow

```text
# One-time, per Git Bash install:
just winfsp-rebaseall          # MUST be run from a fresh cmd.exe

# Cheap, idempotent, safe to run from inside bash:
just winfsp-rebase-check
```

Both wrappers live under `scripts/`:

- `scripts/winfsp-rebaseall.bat` — kills leftover Cygwin processes,
  invokes `/usr/bin/rebaseall -v` through `dash.exe` (the rebase
  driver requires a non-Cygwin parent shell), and prints the
  before/after ImageBase. Returns non-zero with a diagnostic if any
  Cygwin process is still alive.
- `scripts/winfsp-rebase-check.sh` — reads the PE optional-header
  `ImageBase` of the active `msys-2.0.dll` directly with `od` (no
  dependency on `/usr/bin/rebase`) and compares it to the documented
  Cygwin factory range `[0x180040000, 0x2F0000000]`. Exits 0 if the
  DLL is outside that range, 1 if inside, 2 if the DLL can't be
  located.

When `winfsp-rebase-check` reports "NOT rebased", the developer should
close every bash window and run `just winfsp-rebaseall` from a fresh
`cmd.exe`. After the rebase completes, re-launch bash and re-run the
failing WinFsp bench.

## Relationship to the broader AgentHarborFS spec

This document describes a _host-OS-level_ fix. AgentHarborFS's design intent
(see [[AgentHarborFS-Per-process-FS-mounts]] and [[AgentHarborFS-WinFsp-Adapter]])
is that the sandbox creates a per-process DOS device map redirecting
the workspace's original drive letter to the overlay, so the launched
process — including bash and its forked children — sees the workspace
at the _same path it had outside the sandbox_ and never knowingly
operates against `C:\Users\…\AppData\…\agentharborfs\branches\…\`.

Once the per-process DOS device map is implemented, the typical bash
process tree no longer issues file I/O directly through the
WinFsp-mount path: it issues I/O against the substituted drive letter,
which the kernel redirects to the same volume via Object-Manager
symbolic links. Whether that fully eliminates the WinFsp / Cygwin
ImageBase collision for _all_ call paths is an open question; until
the device-map work lands and we measure, rebasing remains the
correct mitigation for any developer running bench / agent workloads
against the WinFsp overlay.

In other words:

- **Today (provisional):** `rebaseall` is required on every Windows
  developer host that runs Cygwin/MSYS2 bash inside the WinFsp
  overlay. The `just winfsp-rebase-check` recipe gates the bench
  pre-flight; if it fails, the bench harness should refuse to run
  the WinFsp configuration with a clear error message.
- **After per-process DOS device map:** revisit whether the collision
  still occurs at all. If it does, keep `rebaseall` as a permanent
  prereq; if it doesn't, retire this document.

## See also

- [[AgentHarborFS-WinFsp-Adapter]] — the host that mounts the overlay.
- [[AgentHarborFS-Per-process-FS-mounts]] — the long-term design that
  makes this workaround obsolete in the common case.
- [Cygwin docs: `rebaseall`](https://cygwin.com/cygwin-ug-net/setup-net.html#setup-rebaseall)
- [Cygwin docs: `fork()` implementation](https://cygwin.com/cygwin-ug-net/highlights.html)
