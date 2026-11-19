<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Cygwin Binary Rebasing for the AgentHarborFS Windows Sandbox

**Status:** Provisional, and **the causal mechanism below is wrong** —
see [Correction (2026-09-16)](#correction-2026-09-16-the-mechanism-in-this-document-is-not-possible).
This document describes a _workaround_ (`rebaseall`) needed on Windows
hosts that run benchmarks or production agents under Cygwin or MSYS2
bash inside an AgentHarborFS sandbox. The **observation** that it
resolves the failure is treated as real; the explanation for _why_ is
not, and the attribution of the failure to the WinFsp transport
specifically has not been established.

A permanent fix is tracked in [[AgentHarborFS-WinFsp-Adapter]] under the
per-process DOS device map work — once the sandbox stops forcing bash's
children to run with the overlay as their CWD, this workaround should no
longer be required for the common case.

> **Terminology.** This document has historically been written about the
> **WinFsp filesystem transport** (`--fs-snapshots agentharborfs` /
> `agentharborfs-winfsp`), which is the Windows transport intended for end
> users — but see the Correction: that attribution is not established.
> Separately, do **not** read "interpose" anywhere below as the
> sandbox-isolation mode (`--sandbox-mode interpose`, the default). The two
> axes are orthogonal — see
> [Local-Sandboxing-on-Windows.md § 1.1](../Sandboxing/Local-Sandboxing-on-Windows.md#11-two-orthogonal-axes-sandbox-mode-vs-filesystem-transport)
> — and the Detours shim DLL is injected under **both** filesystem
> transports, which is precisely why the reproductions to date cannot tell
> the mount and the shim apart.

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

## How WinFsp breaks the invariant — SUPERSEDED, see the correction below

> The following three paragraphs are the **original, incorrect**
> explanation. They are retained verbatim because two other places in
> the tree were written against them — `agentharborfs-winfsp-host`'s
> `VolumeParams` comment and `docs/AgentHarborFS-Overhead-Research-Log.md`
> O4 — and a reader tracing either one needs to find the text it was
> reasoning from. **Do not build on it.**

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

## Correction (2026-09-16): the mechanism in this document is not possible

`PROVED`. Three independent reasons, each sufficient on its own:

1. **`agentharborfs-winfsp-host.exe` is a separate process.** It is
   spawned with `CreateProcessW` (`crates/ah-fs-snapshots/src/winfsp_host.rs`,
   `spawn_host_isolated`). Its request queue, per-IRP buffers and
   ancillary allocations live in **its own** virtual address space. A
   virtual address is per-process on Windows; allocations in the host
   cannot occupy a VA in the forking `bash.exe`, so they cannot displace
   `msys-2.0.dll` there.

2. **The WinFsp driver is kernel-mode, not "in-process".** `winfsp.sys`
   is the FSD; `winfsp-x64.dll` is the user-mode library that the _FSP
   host_ loads in order to serve up-calls. A plain Win32 open on a WinFsp
   volume does not map `winfsp-x64.dll` into the client at all. The
   document conflates the kernel driver with the user-mode host.

3. **Neither setting the code adopted can influence a client's
   address-space layout.** From WinFsp's own
   `FSP_FSCTL_VOLUME_PARAMS` (`winfsp-sys/winfsp/inc/winfsp/fsctl.h`):
   - `:204` — `UINT32 FileInfoTimeout; /* FileInfo/Security/VolumeInfo timeout (millis) */`
   - `:221` — `UINT32 FlushAndPurgeOnCleanup:1; /* keeps file off "standby" list */`

   The first is a **metadata cache lifetime**; the second manipulates the
   system **standby page list**. Both are declared under the header's
   `/* kernel-mode flags */` block (`:216`) and act on the system cache.
   Neither reserves, releases or relocates anything in any client
   process's user-mode VM.

The original text is also internally inconsistent: the host-side comment
derived from it reasons about section objects "backed by user-mode VM in
**our** address space" — the host's — and then claims those same pages
"collide with the child's `msys-2.0.dll` remap" in `bash`. Both cannot be
true.

### What the real cause might be, and how to tell

`INFERRED`. The thing that genuinely _is_ mapped into the client at a
chosen base — and whose allocations run in the child _before_ Cygwin's
`fork_copy` replays the parent's address space — is the **injected
Detours shim DLL** (`agentharborfs_interpose_shim.dll`) and the Rust
runtime initialization inside its `DllMain`.

But note two things before assuming that:

- The shim is injected under **both** filesystem transports
  (`agentharborfs_windows_mode` in `crates/ah-cli/src/sandbox.rs` covers
  the WinFsp spellings as well as `agentharborfs-interpose`), so "the
  shim did it" does not by itself explain why the failure was attributed
  to WinFsp. It does, however, predict that the failure is **independent
  of the transport** — which is a testable discriminator.
- The separately-documented Cygwin/interpose failure is a _different_
  one: Cygwin's `fork_copy` overwrites the Detours entry-point stub so
  the child's `DllMain` never runs, yielding **zero hook coverage** in
  forked children (`crates/agentharborfs-interpose-shim/src/windows/resume_hook.rs`:15-43).
  That is a coverage loss, not a `STATUS_DLL_INIT_FAILED`. Do not merge
  the two.

**The experiment that settles it** (all of it cheap, none of it run yet
at the time of writing): mount a WinFsp branch, launch
`bash -c '$(uname -s)'` with its CWD inside the branch **without the
shim injected**, repeat enough times to beat the ~70 % rate quoted above,
under each of (a) the current `file_info_timeout(0)` /
`flush_and_purge_on_cleanup(true)`, and (b) relaxed `1000` / `false`.
`agentharborfs-winfsp-host` exposes
`AGENTHARBORFS_WINFSP_FILE_INFO_TIMEOUT_MS` and
`AGENTHARBORFS_WINFSP_FLUSH_AND_PURGE_ON_CLEANUP` for exactly this,
without changing the shipped defaults.

Why it is worth doing: those two settings cost **22–33 % of the
metadata overhead on the shipping transport**
(`docs/AgentHarborFS-Overhead-Research-Log.md` O4), and they are being
paid to prevent a mechanism that cannot occur as described.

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

- `scripts/winfsp-rebaseall.bat` — lists, and (with confirmation) kills,
  any process that actually has a module loaded from the target Git-Bash
  install's `usr\bin` (`scripts/winfsp-rebaseall-kill-scope.ps1`; not a
  bare `taskkill /IM bash.exe`-style name match, which used to reach
  every such process on the machine, not just the ones blocking this
  install's rebase — agent-harbor-pm
  `issues/2026-10-29-winfsp-rebaseall-taskkills-msys-processes-host-wide.md`),
  invokes `/usr/bin/rebaseall -v` through `dash.exe` (the rebase
  driver requires a non-Cygwin parent shell), and prints the
  before/after ImageBase. Returns non-zero with a diagnostic if any
  Cygwin process is still alive. Pass `/y` (or `just winfsp-rebaseall /y`)
  to confirm the kill non-interactively; a match left over from a
  *different* concurrent session on this host using the same install must
  still be confirmed, since it genuinely has to exit for `rebaseall` to
  succeed.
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

## Which transport this affects

`INFERRED`, and explicitly **not** established: the failure has only ever
been reproduced with a WinFsp mount present, but every such reproduction
also had the Detours shim injected, so the two have never been varied
independently. Until the experiment above is run, treat this as "a
Cygwin-fork hazard in the Windows sandbox", not as "a WinFsp defect".

For the avoidance of the confusion this document has already caused
once: **WinFsp is the Windows filesystem transport intended for end
users** (see [AgentHarborFS.md](AgentHarborFS.md) § "When to Use Each
Mode" and
[CLI-FS-Snapshot-Provider-Selection.md](../CLI-FS-Snapshot-Provider-Selection.md)).
The interpose transport (`--fs-snapshots agentharborfs-interpose`) is a
measurement instrument and parity vehicle, not a product path, and
nothing in this document implies a ranking between them.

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
