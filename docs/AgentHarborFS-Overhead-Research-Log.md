<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# AgentHarborFS Overhead — Research Log

## Goal

**Understand the precise origin of AgentHarborFS's runtime overhead, to the point
where every millisecond is attributed to a named mechanism, and drive that
overhead as close to zero as the architecture allows.**

This is a product requirement, not a benchmark curiosity: AgentHarborFS sits in
the path of every file operation an agent performs, so its per-operation cost
multiplies across whole builds. The current measured penalty on a real workload
is **3.0x wall-clock** (see [Observation O1](#o1--the-3x-is-real-and-reproducible)),
with **46x on metadata operations** and **4.5x on process spawn**. That is far
too large to ship as the steady state.

### Why this log exists

Two prior attempts to explain this cost each produced a confident mechanism that
later measurement **refuted** (see [Refuted](#refuted-hypotheses)). Both
refutations were cheap; the wasted effort came from not having written down what
had already been tried. This file is the durable record: every hypothesis, the
experiment that tested it, and the observation — including, especially, the
negative results.

**Rules for this log.** Append, don't rewrite. Label every claim `PROVED` (traced
in source or measured) or `INFERRED`. Record the exact command and the machine
state (foreign CPU load, disk free, whether binaries were freshly built — see
[Measurement hazards](#measurement-hazards)). A hypothesis with no experiment is
a note, not a finding.

---

## Terminology

Defined here because this log uses these terms densely and a reader who greps
into the middle will otherwise guess. Every one of them has already caused a
wrong conclusion somewhere in this campaign.

**The safety net** — the §5.8 per-process DOS device map. The sandbox installs a
private device map that redirects the workspace's **drive letter** (`D:` on this
host) so it resolves _into_ the AgentHarborFS branch. Its purpose is fail-closed
defence-in-depth: a syscall that escapes the interpose shim's hooks still lands
in the session overlay instead of the real host workspace.

**net ON / net OFF** — whether that map is installed.

|                                                      | map installed? | `D:` resolves to         | isolation rests on       | adapter in the path                    |
| ---------------------------------------------------- | -------------- | ------------------------ | ------------------------ | -------------------------------------- |
| **net ON** (default; ships)                          | yes            | the AgentHarborFS branch | shim hooks **+** the map | yes — for everything on `D:`           |
| **net OFF** (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`) | no             | the host volume          | shim hooks **only**      | **no** — 0 adapter operations measured |

**net OFF is a measurement configuration, not a shippable posture.** With it off,
a syscall escaping the hooks reaches the real host workspace. It exists to
attribute cost, and `bench/ah_bench.py` prints that caveat beside the number in
the HTML report so it cannot be quoted out of context. **The default is ON and
was deliberately not changed.**

**Why the net dominates every measurement in this log:** a DOS device map
redirects a whole drive **letter** and can never express a subtree. So with the
net on, _everything_ on `D:` — including the MinGW toolchain at
`D:\blocksense-dev-deps\mingw-gcc\…` — resolves through the branch and is served
by the user-mode WinFsp adapter, whether or not the sandbox wanted to mediate it.
This is why net OFF is the instrument: it is the only configuration that
separates **FsCore's** cost from the **transport's**.

**KBP** — the mounted AgentHarborFS volume, i.e. the WinFsp-served filesystem.
Inside the _interpose transport_ it is also the per-file fallback target when
`fd_open` declines forwarding (the bounded T8 case). See the correction below:
that local fallback is **not** a statement that the WinFsp transport is a
fallback.

**FD forwarding** — `fd_open` materialises an upper entry and returns a real
handle, duplicated into the shim via `DuplicateHandle`. The **kernel** then
serves I/O on that handle, with no adapter callback. T4 asserts exactly this.

**FsCore vs adapter vs transport** — `FsCore` is the overlay engine (paths,
branches, copy-up); the _adapter_ is `agentharborfs-winfsp-host` translating
WinFsp callbacks into `FsCore` calls; the _transport_ is how a sandboxed process
reaches `FsCore` at all (a WinFsp mount, or forwarded handles). The campaign's
central result is that the 6.4x shipping penalty is **85% transport**, 15%
everything else — and (2026-09-23) that ~95 % of the operations the transport
serves in interpose mode are the shim's own classifier walking path ancestors
through the § 5.8 map, not traffic the hooks miss. **That walk was removed on
2026-09-24** (the shim's `windows/short_names.rs`): a whole Nim bootstrap went
from 32.1 M to 1.73 M adapter operations; see that entry.

---

## What ships, and what interpose mode is for

**WinFsp is the Windows transport we intend to ship to end users. It is the thing
that must be made fast.** Interpose mode is **not** a product path and **not** a
fallback — it is a _measurement instrument_.

`PROVED` from the code: `crates/ah-cli/src/tui.rs:126-128` documents the
`agentharborfs` value as auto-selecting "FSKit on macOS 15.4+, **WinFSP on
Windows**, FUSE on Linux", and `:158` says the Detours interpose transport "has
materially higher per-syscall cost than WinFSP — **prefer
`agentharborfs-winfsp` on Windows**". So the shipping default is WinFsp, and
interpose is explicitly not recommended for production on cost grounds.

`PROVED`: interpose also carries documented functional limitations.
`Windows-Interpose-Parity.milestones.org:422-435` records that MSYS2/Cygwin bash
on x64 routes file ops through `msys-2.0.dll` straight to `ntdll`, bypassing
kernel32 entirely, so the Win32 hooks were "correct but invisible to MSYS2" and
writes leaked to the host workspace. M3.5 closed that with path-based NT hooks,
but `:5` still records residual limitations (HANDLE inheritance via
`CreateProcessW(bInheritHandles=TRUE)`, mitigated reactively) and `:537` a
calling-convention gap (stdcall vs cdecl).

### Why interpose is nonetheless the right instrument

Because of how it splits the work: a _small routing portion_ runs in user space
while the **kernel delivers most of the file I/O** on a forwarded handle
(`AgentHarborFS-Core.md:41-56`). That isolates **FsCore's** cost from the
**transport's** cost — which is the one number this campaign needs and nobody
has yet.

The programme is therefore:

1. Use interpose to establish that **FsCore itself can run with low overhead**.
2. Then work out how to run **that same FsCore under WinFsp** with similarly low
   overhead.

**Consequence for O1–O2:** those measurements were taken on traffic that transits
the WinFsp host (the whole-drive device-map redirect puts it there), so they are
best read as **WinFsp adapter per-operation cost** — i.e. a direct measurement of
the very thing that must be made fast — rather than as an interpose defect.

**Consequence for the instrument:** if interpose-mode traffic transits the WinFsp
host, interpose is _contaminated_ as a measuring device — it would be reporting
the transport it is supposed to factor out. Establishing whether that is
happening is the prerequisite for everything else.

### A correction, recorded so it is not repeated

An earlier revision of this log framed WinFsp/KBP as "a fallback" and concluded
the implementation had "diverged" by becoming mount-dominated. **That was wrong.**
It came from reading `AgentHarborFS-Core.md:54` — "Fallback (KBP only, never real
syscalls): when forwarding is unavailable, the shim falls back to the mounted
AgentHarborFS volume **for that process**" — as a statement about the WinFsp
_transport_. It is not: it describes a _local, per-file fallback inside interpose
mode_, for the bounded case T8 names (big file, no reflink). The WinFsp transport
is the product.

`INFERRED`, and worth fixing in the specs: the confusion is easy to fall into
because **"interpose mode" names two orthogonal axes**.
`Local-Sandboxing-on-Windows.md:23-45` uses it for the _sandbox isolation_ mode
(`--sandbox-mode interpose` vs `appcontainer`), while the AgentHarborFS specs use
it for the _filesystem transport_ (`--fs-snapshots agentharborfs-interpose` vs
`agentharborfs-winfsp`). A sandbox in `--sandbox-mode interpose` can perfectly
well use the WinFsp transport — and by default does.

### Design intent, per the specs

| Mechanism                                           | Spec                                              | What it says                                                                                                                                                                                            |
| --------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| FD forwarding is the primary path                   | `specs/AgentHarborFS/AgentHarborFS-Core.md:41-56` | `fd_open(req)` materializes an upper entry and returns a **transferable upper handle**; on Windows it is "duplicated via `DuplicateHandle` to shim process". The kernel then serves I/O on that handle. |
| KBP (the WinFsp mount) is a **fallback**            | `AgentHarborFS-Core.md:54`                        | "**Fallback (KBP only, never real syscalls)**: When forwarding is unavailable, the shim falls back to the **mounted AgentHarborFS volume (KBP)** for that process."                                     |
| …used only when forwarding is declined              | `Local-Sandboxing-on-Windows.md:199`              | "Hidden **WinFsp KBP fallback mounts** exist only for correctness when FD forwarding is declined."                                                                                                      |
| …and it is expected to be rare                      | `Local-Sandboxing-on-Windows.md:245`, `:903`      | The shim "may fall back to a hidden AgentHarborFS/WinFsp mount"; observability is expected to report "forwarded-handle vs hidden-mount **fallback rates**".                                             |
| Declining is a bounded, specific condition          | `AgentHarborFS-Core.md:47-50`                     | Forwarding is declined with `FORWARDING_UNAVAILABLE` only when the file exceeds `interpose-max-copy-bytes` **and** reflink is unavailable.                                                              |
| The shim is the security boundary, not the redirect | `Local-Sandboxing-on-Windows.md:303`              | "subst is NOT the primary isolation mechanism in `agentharborfs-interpose` mode — the shim's hook coverage is."                                                                                         |

**Read correctly, these describe interpose mode's internals**, not a ranking of
the two transports: within an interpose session, opens should be forwarded
handles served by the kernel, and the mount should carry only the bounded T8 case.
That is what makes interpose usable as an instrument. It says nothing about
WinFsp-the-product, which is the shipping transport regardless.

### The spec already states the performance contract — and names it

`specs/AgentHarborFS/AgentHarborFS-Core-Testing.md:12-19` defines the
acceptance tests. Three of them are this campaign's bar, and they are far
stricter than "as small as possible":

| #      | Requirement                 | Spec text                                                                                                           |
| ------ | --------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| **T4** | **Interpose zero-overhead** | "Under shim, open→write→read→mmap large file; assert **no adapter read/write callbacks**; contents correct."        |
| **T3** | KBP cache-warm throughput   | "Re-read same 1 GiB; expect **≥ 90% of host-FS direct read**."                                                      |
| **T8** | Large file, no reflink      | "Interpose open on big file where no reflink exists → `FORWARDING_UNAVAILABLE`; same app can still open via mount." |

The spec's own name for the interpose requirement is **"Interpose
zero-overhead"**, and its assertion is that the adapter sees **no read/write
callbacks at all** — because the kernel serves the forwarded handle. T8 fixes the
fallback as a _bounded exception_: big file, no reflink. T3 holds even that
fallback to 90% of native.

Measured reality (O1–O2): 3.0x wall, 4.5x spawn, **46x metadata**, with the
adapter serving essentially everything. That is not a missed optimisation
target — **it is a violated requirement.**

### The requirement has no implementing test

`PROVED`: searching the Rust sources for T3/T4/T8 or any "no adapter callback"
assertion returns **nothing**. The zero-overhead requirement — the one property
whose failure would immediately expose a drift from forwarding to
adapter-served I/O — was never given a test.

`INFERRED`: that is why the divergence in H1 could develop silently through a
series of individually-reasonable fixes. **Writing T4 is therefore both the
diagnostic and the regression guard**, and it should come out of H1 whatever the
verdict.

### Specs to consult (the AgentHarborFS set lives in `specs/`)

`specs/AgentHarborFS/` — 30+ documents. The ones bearing directly on this
campaign, beyond `AgentHarborFS-Core.md` and `AgentHarborFS-Core-Testing.md`:

- `Windows-FS-Hooks.md` — the hook set that _is_ the routing layer
- `AgentHarborFS-WinFsp-Adapter.md` — the adapter whose callbacks T4 forbids
- `AgentHarborFS-Control-Messages.md` — the `fd_open` / `FORWARDING_UNAVAILABLE`
  control plane (`:34` documents the decline-and-fall-back-to-KBP handshake)
- `AgentHarborFS-Per-process-FS-mounts.md` — per-process mount and device-map design
- `Windows-Interpose-Parity.milestones.org` — interpose parity status
- `Cygwin-Binary-Rebasing.md` — directly relevant to O3's Cygwin `stat` cost and
  to the cache settings O4 must not break
- `Branch-Directory-Architecture.md` — branch layout the two-`FsCore` divergence touches

Plus `specs/Sandboxing/Local-Sandboxing-on-Windows.md` for the sandbox
side. Note `AgentHarborFS.status.md` and `Windows-Interpose-Parity.milestones.org`
may already record known gaps — read them before assuming anything is news.

---

## Observations

### O1 — The 3x is real and reproducible

`PROVED`. Real workload (`csources_v3` fetch + full MinGW build inside the
sandbox), same binaries, warm caches, back-to-back, **no foreign cargo running**
(verified via `Get-CimInstance Win32_Process` before each run):

| configuration                                           | wall                  |
| ------------------------------------------------------- | --------------------- |
| device map ON                                           | **522 s** / **555 s** |
| device map OFF (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`) | **185 s**             |

Run-to-run spread for the same configuration is wide — 426, 496, 522, 555, 584 s
— so **only differences larger than ~25% are meaningful** from single samples.

### O2 — The cost is per-operation, and concentrated in metadata

`PROVED`. In-sandbox micro-benchmark, two samples each, contention-matched:

| operation                                   | map OFF          | map ON             | host, un-sandboxed |
| ------------------------------------------- | ---------------- | ------------------ | ------------------ |
| 50 × `gcc --version` (process spawn)        | 3359 ms (67 ms)  | 15254 ms (305 ms)  | 1024 ms (20 ms)    |
| 2000 × `test -f <out-of-workspace D: file>` | 809 ms (0.40 ms) | 35643 ms (17.8 ms) | —                  |

So: **4.5x on spawn, 46x on metadata.** A single `test -f` costs ~18 ms where the
host costs ~0.4 ms. This is the shape of a user-mode round-trip per operation,
not of a fixed setup cost.

### O3 — Most of the taxed operations are not visible to path hooks

`PROVED` from the shim's own hook log for one `gcc.exe`: **26 path-hook calls
total**, while that process costs roughly **200 WinFsp operations**. The
difference happens where no path hook exists:

- the image open, section creation and page-ins the kernel performs inside
  `NtCreateUserProcess`;
- Cygwin's `stat` path, which issues many NT calls per `test -f`.

`INFERRED`: this is why a user-space routing fix cannot recover the cost — the
routing layer never sees most of the traffic.

> **Refuted 2026-09-23 (escape census).** The ~174 operations missing from the
> hook log were overwhelmingly the shim's **own** I/O — `canonicalize_for_daemon`
> calls `GetLongPathNameW` on every classified path, which walks the path's
> ancestors through the map under the hooks' re-entrancy guard, unlogged. The
> kernel's image traffic is 1.8–4.2 % of adapter operations. Gating that one
> call removed ~90 % of a `gcc` compile's adapter operations, so a user-space
> fix _can_ recover most of the cost. See the 2026-09-23 entry.
>
> **Fixed 2026-09-24.** The call is gone; the classifier resolves 8.3 names
> only where they can alias a classification root, against the host volume.
> See the 2026-09-24 entry.

### O4 — The kernel metadata cache is deliberately disabled

`PROVED`. `crates/agentharborfs-winfsp-host/src/main.rs:3535-3536` sets
`file_info_timeout(0)` and `flush_and_purge_on_cleanup(true)`, which disable the
kernel's metadata cache and drop cached sections on every handle cleanup.
Relaxing them to `1000`/`false` recovers **22–33%** (stats 36905 → 24748 ms,
spawns 14950 → 11727 ms) — and still leaves the redirected path ~30x slower.

Those settings were left alone at the time because they are documented as
guarding a Cygwin fork/VM-layout failure. **See O5 — that justification does not
hold up.**

### O5 — The justification for O4's settings is mechanically impossible

`PROVED` by reading it. The rationale for disabling the kernel metadata cache
appears in two places, and both rest on the same categorical error.

`specs/AgentHarborFS/Cygwin-Binary-Rebasing.md:56-63` asserts: "The WinFsp
file-system driver is **in-process**: when a Win32 process opens a file on a
WinFsp volume, the driver makes synchronous up-calls to the user-mode FSP host
(`agentharborfs-winfsp-host.exe`). The host maintains a request queue, a per-IRP
buffer pool, and a set of large ancillary allocations whose effective addresses
fall — in practice — near `0x210000000`, which is exactly the Cygwin factory
ImageBase for `msys-2.0.dll` (`0x210040000`)."

The code comment above `main.rs:3623` repeats it, reasoning about "user-mode VM
in **our address space**. Any of those that are still alive when fork-replay runs
can sit at the VA the child wants for `msys-2.0.dll`."

**Both are wrong in the same way.** `agentharborfs-winfsp-host.exe` is a
_separate process_. Its request queue, IRP buffers and ancillary allocations live
in **its own** virtual address space and cannot occupy a VA in the forking
bash/Cygwin process. And the WinFsp _driver_ is kernel-mode (`winfsp.sys`), not
"in-process" — the two have been conflated. A plain Win32 file open on a WinFsp
volume does not map `winfsp-x64.dll` into the client at all.

`INFERRED`, and the obvious candidate: the thing that genuinely _is_ mapped into
the client's address space at a chosen base, and genuinely does break Cygwin
`fork()`'s section-replay equality check when it cannot be reproduced in the
child, is **the injected Detours interpose shim DLL** — an _interpose_ concern,
not a WinFsp one. "Cygwin binary rebasing" is the classic remedy for exactly that
class of DLL base-address collision.

`INFERRED`: the terminology got crossed because the benchmark scripts used
"WinFsp" loosely for the whole AgentHarborFS sandbox, and the document inherited
it. Note the empirical observation in that doc — ~70% of bash launches failing on
a cold mount — may well be real; it is the _explanation_ that is unsound, and
therefore the _attribution_ of the fix.

**Why this matters more than the terminology:** O4's 22–33% is being paid to
prevent a mechanism that cannot occur as described. If the Cygwin fork failure is
an injected-DLL problem, then the kernel metadata cache can very likely be
re-enabled for the WinFsp transport — which is the shipping path — with no Cygwin
exposure at all.

**Next experiment (cheap, high value):** relax `file_info_timeout` to `1000` and
`flush_and_purge_on_cleanup` to `false`, then run the Cygwin fork reproducer
(`bash` in a WinFsp-overlay branch issuing `$(uname -s)`) **with the interpose
shim not injected**, repeated enough times to beat the quoted 70% rate. No
failures ⇒ the settings are guarding the wrong mechanism and the 22–33% is
recoverable. Failures ⇒ the mechanism is real but mis-explained, and the
explanation still needs fixing.

---

## Refuted hypotheses

Recording these precisely, because both were confidently argued before being
measured.

### R1 — "The binding is nearly free, so it cannot explain the slowdown"

**Refuted.** The reasoning was that making the device map reach descendants costs
one `NtOpenDirectoryObject` + one `NtSetInformationProcess` in `DllMain`. True,
but irrelevant: the cost is not the binding, it is what the redirect does to
every subsequent path resolution.

### R2 — "The 3x is the honest price of isolation"

**Refuted** by O1's third configuration and by `Local-Sandboxing-on-Windows.md:303`.
Workspace isolation is enforced by the hooks and daemon in **all** configurations;
the device map adds defence-in-depth against an _unhooked_ syscall aimed at the
workspace. The tax is paid by traffic the sandbox does not want to mediate at all.

### R3 — "Respelling read-only passthrough paths past the device map will recover it"

**Refuted by direct measurement.** The idea: out-of-workspace paths are already
classified as `ReadOnlyPassthrough`, so rewrite them to a device-map-independent
spelling (`\??\Volume{guid}\…`) and let the kernel resolve straight to NTFS.

Implemented and measured: **522 s with respelling ON vs 555 s OFF** — ~33 s of a
~370 s tax, i.e. **inside the run-to-run spread**. The micro-benchmark moved
neither number (O2). The mechanism engaged exactly as designed (11 of 26 path
hooks respelled) and still did not matter, because of O3.

> **Explanation corrected 2026-09-23.** The measurement stands; "because of O3"
> does not. Respelling rewrites the final call, but the classifier has already
> walked the path's ancestors through the map with `GetLongPathNameW` before it
> runs — and that walk, not image traffic, is most of the adapter's work (see
> the O3 note and the 2026-09-23 entry). The walk is gone since 2026-09-24, so
> the respelling is worth re-measuring; not done in that entry.

Shipped **opt-in and off by default** (`AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL`).
The work was not wasted — it forced the classification audit that found a sandbox
escape (see [Incidental findings](#incidental-findings)) — but it is not the fix.

---

## Open hypotheses, highest value first

### H1 — Interpose mode may not be using FD forwarding at all

**This is the first thing to test, and the campaign's opening move.** The spec
(above) says forwarding is the primary path and the WinFsp mount is a per-process
fallback for a bounded condition. Every measurement in O1–O3 is consistent with
the opposite: the mount carrying essentially all traffic.

Prima facie evidence of divergence, all `PROVED` in source but **not yet
assembled into a verdict**:

- `crates/ah-cli/src/sandbox.rs:2324-2329` includes `AgentHarborFsInterpose` in
  `use_winfsp_overlay_redirect`, so an interpose session **installs the WinFsp
  overlay device map** and points the drive at the branch root.
- `sandbox.rs:2833-2838` still claims the WinFsp overlay and the interpose safety
  net are mutually exclusive. They are not. **Stale comment, already flagged.**
- `sandbox.rs:2626-2637` says the interpose daemon was _deliberately widened_ to
  WinFsp mode to close a write-leak regression, while the shim's own
  `windows/mod.rs:276-283` describes WinFsp mode as daemon-less. **The source
  contradicts itself about intent.**
- There are **two `FsCore` instances with disjoint backstores** for one
  WinFsp-mode session (`agentharborfs-winfsp-host/src/main.rs:2897` and
  `agentharborfs-daemon/src/daemon.rs:975`), and `ah-cli/src/sandbox.rs:5777`
  gives the interpose daemon a _fresh_ `tempfile::tempdir()` backstore. No
  "attach to an existing core" constructor exists.
- The Windows shim never issues `branch_bind` (only the Unix shim does), so
  daemon writes land in `BranchId::DEFAULT` while the WinFsp view is
  `\branches\<created id>`.
- `INFERRED` (prior investigation): the daemon widening was a workaround for the
  device map not reaching descendants — which has since been fixed — so it may
  no longer be needed.

**Questions to answer, in order:**

1. Does `fd_open` / handle duplication actually run in a Windows interpose
   session? Instrument and count: **forwarded opens vs mount-served opens**, which
   `Local-Sandboxing-on-Windows.md:903` says should be observable anyway.
2. If forwarding is not running, is that because it was never implemented on
   Windows, because it is declining (`FORWARDING_UNAVAILABLE`), or because the
   redirect means requests never reach it?
3. If it is declining, what is `interpose-max-copy-bytes` in practice, and is
   reflink available on the backstore volume?
4. Is the whole-drive redirect in interpose mode specified, or did it arrive as a
   fix and never get reconciled with §5.8/§5.10?

### H2 — The per-operation cost of the WinFsp path itself

Even as a fallback, ~18 ms per metadata operation is high. O4 shows 22–33% is
cache policy. Worth a separate look at the branch's per-operation cost, but **only
after H1** — if forwarding should be carrying this traffic, optimising the
fallback is the wrong target.

### H3 — Process spawn (4.5x) may have a different cause than metadata (46x)

O3 attributes spawn cost to image open / section creation / page-ins inside
`NtCreateUserProcess`, which no path hook sees. If forwarding cannot cover image
loads by construction, spawn may need its own mechanism. Unresolved.

> **2026-09-23:** image traffic is measured at 1.8–4.2 % of adapter operations;
> the spawn cost of a `D:`-resident child is mostly the classifier walking the
> toolchain paths that child names. See the 2026-09-23 entry. That walk is
> removed as of 2026-09-24.

### H4 — Measure the recent lookup costs

Three transparency fixes each added per-lookup work and recorded it as "not
benchmarked". None is known to be expensive; none has been measured:

- **WinFsp passthrough lookups** pay one `std::fs::canonicalize` of the
  parent (an open, a final-path query, a close) so `GetSecurityByName` can
  answer `STATUS_REPARSE` for a path through a link (8fc2cbcb1; the
  2026-10-03 M4 entry). It is on the bench-nim toolchain path.
- **Carve-out paths** pay one `GetFileAttributesW` per component below the
  carve-out root, plus one `FSCTL_GET_REPARSE_POINT` per link found
  (`resolve_carveout_links`, 4484bfc30; the 2026-10-03 M3 entry). Carve-outs
  are not on the bench-nim path, so this needs a workload that has one.
- **Workspace listings** through `NtQueryDirectoryFile` pay one extra
  enumeration of the lower directory (`LowerFs::identities_in`) when an entry
  is not yet in the branch, to report each entry's file identity (aab70be62;
  the 2026-10-05 "A workspace object reports the overlay's identity" entry).

The check: a bench-nim cell on each transport against the tree before and
after each change (state the samples; hazards 1–2 apply), and a carve-out
workload for the second.

---

## Measurement hazards

Learned the hard way; ignore these and you will measure noise.

1. **Run-to-run spread is ±25%** on this host (O1). Never conclude from single
   samples; state your samples.
2. **Foreign CPU load invalidates timings.** Other projects share this machine
   (`D:\metacraft` ~362 GB, `D:\ah\repro-support` ~260 GB,
   `D:\ah-codex-targets` ~205 GB) and run their own cargo builds. Check
   `Get-CimInstance Win32_Process` before _and_ after, and say so.
3. **`just test-rust-package-focused ah-cli …` silently tests a STALE interpose
   DLL.** The cdylib is not in `ah-cli`'s build graph; only
   `just build-interpose-test-binaries` builds it. This cost one full 500 s
   measurement that looked like a real result. **Always rebuild the shim first.**
4. **`df -h /d` under Git Bash reports stale figures** (it under-reported by
   ~270 GB after a `cargo clean`, and large deletions take a minute to settle).
   Use `$d = Get-PSDrive D; "{0:N1} GB free" -f ($d.Free/1GB)`.
5. **A full disk never says "disk full"** — it appears as `LNK1108`,
   `STATUS_DLL_INIT_FAILED (0xC0000142)`, "could not compile" with no
   diagnostic, or a silently killed rustc. Check free space before diagnosing any
   build failure. The drive has hit 0 bytes four times during this work.
6. **A single bench cell beats the full matrix** for iteration:
   `just bench-nim --fs agentharborfs-interpose --snapshot-modes none --sandbox yes`
   (`--sandbox` takes `yes|no|both`; `--no-rebuild` skips the cargo build).
7. **Instrument the enable/disable state.** "Never engaged" and "engaged and
   didn't help" are indistinguishable without a log line; add one before
   measuring.
8. …through **29**: see the "New measurement hazards" sections in the
   2026-09-16, the two 2026-09-17, the 2026-09-23 and the 2026-09-24 log
   entries below. Hazards 25–29 (2026-09-24) cover the suite's `%TEMP%`
   having no 8.3 names, MSYS2 collapsing `\\` in a `bash -c` line, an old
   shim against a new host not being a fair "before", a lenient join hiding
   join-key bugs, and a hung MSYS2 init looking like a slow bench cell.
   Hazards 20–24 (2026-09-23) cover `just test-*` killing a bench in the same
   worktree, debug `ah` injecting the release shim, an `ah`-spawned host
   losing its last counters/census interval, a reused
   `AGENTHARBORFS_FUSE_MOUNT_POINT` merging sessions, and MSYS2 splitting
   `D:/…` PATH entries. Hazards 14–19 (the
   later 2026-09-17 entry) cover an op-counters probe swamping its own stage
   deltas, the counters' own cost, `AGENTHARBORFS_DISABLE_REFLINK` silently
   relocating the backstore, a foreign `ah agent sandbox` session being worse
   contention than foreign `cargo`, using `AGENTHARBORFS_FUSE_MOUNT_POINT` to
   get a dedicated host instead of disturbing someone else's, and
   `Win32_Thread` queries hanging on a process hung in the hooked path.
   Hazards 8–13 cover the
   `test-rust-package-focused`-versus-`cargo build` fingerprint thrash (now
   fixed in the `Justfile`), workspace-wide `--all-targets` clippy filling the
   disk, `fsutil` being unable to prove a block clone on ReFS, this repo's own
   harness putting `TMPDIR` on the workspace volume, ReFS accounting large
   writes lazily, the op-counters publisher's 100 ms lag, and `std::fs::copy`
   silently block-cloning on a Dev Drive.

---

## Incidental findings

Not overhead, but found while investigating it and worth keeping attached to this
thread.

- **Sandbox escape, fixed.** The volume-GUID / NT-device namespaces were an
  unconditional skip-list pass-through, so a sandboxed process could read **and
  write** any workspace file by naming it
  `\??\Volume{<workspace-volume>}\<workspace-relative-path>`, bypassing daemon
  mediation and the M4 write-deny. Closed by classifying those spellings.
- **`Local-Sandboxing-on-Windows.md` §5.8 was stale**, describing the interpose
  safety net as redirecting to an unreachable NT device — superseded by the
  2026-07-30 branch-overlay decision record. Corrected; §5.10 added.
- **Blacklist metadata leak, open.** `NtQueryAttributesFile` /
  `NtQueryFullAttributesFile` never consult `is_blacklisted`, unlike
  `NtCreateFile`/`NtOpenFile`, so a blacklisted path's existence, size and
  timestamps leak even though opens are denied.
- **§ 5.8 net missing from MSYS2 grandchildren, fixed 2026-09-23.**
  `AGENTHARBORFS_DEVICE_MAP_DIRECTORY` was not re-injected by the shim's
  `CreateProcess*` hooks; see the 2026-09-23 entry, Result 4.
- **Exact-name `FindFirstFileW` misses later entries of a large pass-through
  directory, fixed 2026-09-24.** The adapter wrote WinFsp's end-of-directory
  marker into every full `ReadDirectory` buffer; see the 2026-09-24 entry.
  (The adapter's own-namespace listing, `list_branch_path`, still has a
  related paging defect recorded there.)

---

## Log

### 2026-09-16 — Campaign opened

Goal, spec baseline, and O1–O4 / R1–R3 transcribed from the preceding
investigation. First action: the **H1 spec-divergence assessment** — establish
whether Windows interpose mode is using FD forwarding as specified, or has
drifted into a KBP-dominated architecture, before spending any further effort on
optimisation.

Two findings reframed the campaign before it started:

1. The spec does not merely want low overhead — `AgentHarborFS-Core-Testing.md`
   **T4 is named "Interpose zero-overhead"** and asserts _no adapter read/write
   callbacks_. So the measured 46x metadata cost is a violated requirement, not
   an unmet aspiration.
2. **T4 has no implementing test.** Nothing in the Rust sources asserts the
   absence of adapter callbacks, which is the single property whose failure would
   have caught this drift the day it appeared.

Consequently the H1 assessment is scoped to produce _both_ a verdict and a T4
regression test, whichever way the verdict goes.

### 2026-09-16 — H1 answered: interpose mode is not a clean instrument

**Machine state for everything below.** Windows 11 Pro 26200. Workspace on
`D:` (**ReFS**, 30–43 GB free during the session); `%TEMP%` and
`%LOCALAPPDATA%` on `C:` (**NTFS**). Foreign CPU load was present for the
whole session and is **not** matched across configurations —
`Get-CimInstance Win32_Process` showed two other Cargo consumers throughout
(`D:\blocksense-dev-deps` clippy/check, `D:\ah\repro-support` and
`D:\ah-codex-targets` test runs), with `Win32_Processor` load averaging ~51 %.
**No absolute wall-clock figure is reported in this entry, deliberately.**
Everything below is source-traced, an _operation count_, or a _ratio of two
quantities measured in the same run_ — all three are immune to CPU contention.
The one place absolute latency appears (the per-callback means) is flagged as
indicative rather than a benchmark, and the caveat is stated where it is used.

#### Verdict on H1

`PROVED`. **FD forwarding runs on Windows and carries the data path for
every open a hook sees.** The H1 hypothesis as posed — "interpose mode may
not be using FD forwarding at all" — is rejected.

But the thing H1 was pointing at is real, and under the corrected framing it
matters more, not less: **a Windows interpose session unconditionally mounts a
WinFsp volume and points the workspace's whole drive letter at it.**
Everything the shim does not hook therefore transits
`agentharborfs-winfsp-host`. So in its **default** configuration the interpose
transport is **not a clean measurement instrument**: it measures the WinFsp
path too, and the `FsCore`-versus-transport split the campaign needs cannot be
read off it.

Of H1's three candidate causes — never implemented / implemented but declining
/ implemented and working but bypassed — the answer is the **third**, with a
refinement that changes the fix: the requests do not fail to _reach_ forwarding
because the redirect intercepts them. They never enter the shim at all (O3),
and the redirect is simply what they resolve through once the kernel has them.

#### The chain, in source

1. `crates/ah-fs-snapshots/src/agentharborfs.rs:1210` gates the mode-dispatch
   block (`AgentHarborFsMode::Fuse` / `Interpose`) to
   `#[cfg(any(target_os = "macos", target_os = "linux"))]`. The Windows block
   at `:1427-1509` runs for **every** mode, never reads `self.mode`, and calls
   `ensure_process_winfsp_host(repo)` at `:1492`. `--fs-snapshots
agentharborfs-interpose` therefore produces a `PreparedWorkspace`
   identical in shape to `--fs-snapshots agentharborfs`.
2. `agentharborfs.rs:3670-3680` creates a branch carrying the workspace's
   drive-relative prefix; `:3719-3725` returns
   `exec_path = <mount>\branches\<id>\<drive-relative-workspace>`.
3. `crates/ah-cli/src/sandbox.rs:2362-2367` includes
   `FsSnapshotsType::AgentHarborFsInterpose` in `use_winfsp_overlay_redirect`,
   gated only by `interpose_device_map_enabled()` — on by default.
   `sandbox.rs:6179-6293` points the workspace's drive letter, **and every
   additional drive letter named by an `--overlay` / `--mount-rw` /
   `--blacklist` entry** (`:6282-6291`), at that branch root.
4. `sandbox.rs:2676-2707` additionally spawns a per-session
   `agentharborfs-daemon` (`needs_interpose_plumbing` covers both Windows
   AgentHarborFS transports) with `--lower-dir <workspace>` and a backstore
   from `tempfile::Builder::new().tempdir()` (`:5892-5896`).
5. Forwarding runs: `crates/agentharborfs-daemon/src/daemon.rs:5631`
   `windows_fd_open` resolves via `FsCore::fd_open_windows_resolve`
   (`crates/agentharborfs-core/src/vfs.rs:7702`), opens the backstore file
   with `CreateFileW` (`daemon.rs:5735-5782`), then
   `OpenProcess(PROCESS_DUP_HANDLE)` + `DuplicateHandle`. Shim call sites:
   `agentharborfs-interpose-shim/src/windows/hooks.rs:545`, `:623`, and
   `windows/nt_hooks.rs:831`.

So a Windows interpose session runs **two `FsCore` instances with disjoint
upper layers**, and the child's drive letter points at the one that is _not_
serving the forwarded handles:

| path             | upper layer                                              | reached by                    |
| ---------------- | -------------------------------------------------------- | ----------------------------- |
| forwarded handle | the per-session daemon's `tempfile::tempdir()` backstore | opens a shim hook sees        |
| WinFsp adapter   | the host's `default_backstore_root(<ws>)`                | every resolution no hook sees |

They are also **named** differently: only the Unix shim issues `branch_bind`
(`agentharborfs-interpose-shim/src/unix/mod.rs:2423` is the sole call site), so
the daemon serves every shimmed Windows process out of `BranchId::DEFAULT`
while the mount serves `\branches\<created id>`.

#### What this does to the existing numbers

`PROVED` by measurement, for the first time. The new counters, read from the
T4 run (a single 32 MiB probe under `bash` in an interpose session), say what
the mount is actually carrying:

| adapter callback       | calls | of which pass-through | share of that callback's **time** spent on pass-through |
| ---------------------- | ----- | --------------------- | ------------------------------------------------------- |
| `get_security_by_name` | 358   | 235 (66 %)            | **87.8 %**                                              |
| `open`                 | 342   | 235 (69 %)            | **87.2 %**                                              |
| `get_file_info`        | 703   | 501 (71 %)            | **96.4 %**                                              |
| `read`                 | 113   | 113 (**100 %**)       | **100 %**                                               |
| `read_directory`       | 232   | 146 (63 %)            | 49.8 %                                                  |

Across the whole session: **2437 adapter operations, ~99.4 ms of adapter time,
of which ~75.7 ms (76 %) was spent serving `BranchPassthrough`** — real host
objects _outside_ the workspace, reached only because the § 5.8 device map
re-points the whole drive letter. Every byte the adapter read in this session
was pass-through: `read_overlay = 0`.

So O1's 3.0x and O2's **46x metadata / 4.5x spawn — both measured with the
device map ON — are dominated by the WinFsp adapter serving traffic the sandbox
had already decided not to mediate.** They are a measurement of the shipping
transport's cost on that traffic, not of interpose overhead. That is a more
useful result than the one the campaign was looking for.

It also shows the campaign is missing a cell. The decomposition needs a 2×2,
and only two of the four squares have ever been measured:

|                                  | map OFF (clean instrument)                                                  | map ON / WinFsp                                                                                            |
| -------------------------------- | --------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| **out-of-workspace** metadata op | host NTFS, `FsCore` not involved at all — **0.40 ms** (O2)                  | WinFsp `BranchPassthrough`; `FsCore` does only `classify_path` + one `symlink_metadata` — **17.8 ms** (O2) |
| **in-workspace** metadata op     | `FsCore` + forwarding IPC, no transport in the data path — **NOT MEASURED** | `FsCore` + WinFsp transport — **NOT MEASURED**                                                             |

Two things fall out:

- **O2 already measured the pure-transport cell by accident.** The
  out-of-workspace row differs by ~17.4 ms with essentially no `FsCore` work on
  either side, so ~17.4 ms is transport + adapter, full stop. `PROVED` as
  arithmetic on O2, and the "no `FsCore` work" half is now measured rather than
  read off the source: the pass-through arms of `get_file_info` and `read`
  account for 96 % and 100 % of those callbacks' time respectively, and their
  only core interaction is `classify_path` plus one host metadata syscall.
- **The cell the campaign actually needs — in-workspace, map OFF — has never
  been measured.** That is the `FsCore`-only number. Nothing in O1–O5 contains
  it. Getting it is the single highest-value next measurement, and it requires
  `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` (to clean the instrument) plus a
  workload whose paths are _inside_ the workspace (O2's `test -f` probe was
  deliberately outside it).

**And the 17.4 ms is now decomposed.** The same snapshot gives per-callback
mean latencies: `get_security_by_name` 38 µs, `open` 42 µs, `get_file_info`
41 µs, `read` 52 µs, `read_directory` 153 µs, `close` 1.1 µs, `cleanup`
0.2 µs — **~41 µs mean over 2437 operations.** That is an ordinary WinFsp
user-mode round trip.

Therefore O2's ~17.8 ms per in-sandbox `test -f` is **not** one slow adapter
call. At ~41 µs per call it implies on the order of **~440 adapter operations
per `test -f`**. `INFERRED` from dividing one measurement by another taken on
a different workload, so treat the number as an order of magnitude — but the
_conclusion_ is robust and it redirects H2 completely: **the target is
operation count, not adapter speed.** That points at O3 (Cygwin's multi-call
stat path) and at the whole-drive redirect putting every path resolution on
that drive through a user-mode filesystem, and it makes `FileInfoTimeout` —
O4/O5's subject — the single most promising lever, because its whole job is to
stop the kernel re-asking.

Caveat, stated plainly: these means come from a **single-process, low-concurrency**
session. `FsCore`'s global `nodes` mutex (see H2 below) would not show
contention here, so a process tree could look very different. Re-running the
counters on a bench workload is the narrowest experiment that settles it.

#### Question 3 — declining, `interpose-max-copy-bytes`, reflink

`PROVED`. Forwarding never declines for the reason the spec describes, and the
one decline path that exists is wrong in a different way:

- `FORWARDING_UNAVAILABLE` exists **only on Unix**
  (`agentharborfs-interpose-shim/src/unix/mod.rs:56`). No Windows source file
  contains it.
- `fd_open_windows_resolve` never consults reflink. Its only size gate is
  `vfs.rs:7935` (`if attrs.len > self.config.interpose.max_copy_bytes`), which
  returns `FsError::Unsupported` → `posix_errno::EIO`
  (`daemon.rs:5722-5725`). `AgentHarborFS-Core.md:47-50` specifies reflink
  first, bounded copy second, and declining only when size exceeds the
  threshold **and** reflink is unavailable; `:54` says a decline must fall back
  to the mount for that file. On Windows a >threshold first open of a
  lower-only workspace file is a hard `EIO` instead. **T8 is therefore
  unimplementable on Windows as specified — spec right, code wrong.**
- `interpose.max_copy_bytes` in practice: **64 MiB**
  (`agentharborfs-core/src/config.rs:767`); `require_reflink` **false**
  (`:768`).
- **Reflink is unavailable by construction, and this is a real defect on the
  shipping transport too.** `backstore_base_dir()` (`config.rs:251-265`)
  resolves to `%LOCALAPPDATA%\AgentHarbor\agentharborfs-backstores` — always
  the user-profile volume. The interpose daemon's backstore is worse:
  `tempfile::tempdir()` → `%TEMP%` (`sandbox.rs:5892-5896`).
  `FSCTL_DUPLICATE_EXTENTS_TO_FILE` is intra-volume — `reflink.rs:275` and
  `:499` both record "src and dst on different volumes" as the cross-volume
  outcome — so **for any workspace whose volume differs from the user-profile
  volume, copy-up can never take the reflink path regardless of filesystem
  support.** On this host that is exactly the case: workspace on D: (ReFS,
  which _does_ support block cloning), backstores on C: (NTFS). This directly
  defeats the stated intent of `config.rs:380-381` ("so upper-layer writes
  land on a real filesystem and the reflink/clonefile/block-clone optimization
  in `crate::reflink` can actually fire"). Both transports pay it.

#### Question 4 — is the whole-drive redirect specified?

`PROVED`: **yes.** `Local-Sandboxing-on-Windows.md` § 5.8 describes the
branch-root target verbatim and cites the 2026-07-30 decision record
(`Windows-Sandbox-Path-Class-Enforcement.milestones.org:182-224`); § 5.10
documents the pass-through consequence. H1 listed this as possibly
unreconciled; it is not. What was unreconciled is everything _around_ it —
see the disagreements below.

#### Spec-vs-code disagreements, with both sides cited

1. **"There is no kernel-level mount" vs. an unconditional mount.**
   `Windows-Interpose-Parity.milestones.org:26-27` (`:last_updated: 2026-05-27`)
   against `ah-fs-snapshots/src/agentharborfs.rs:1492`.
   **The spec should change** — and the reason is not cosmetic: the mount's
   presence is what contaminates the instrument. Amended in place, with the
   diagnostic consequence stated; M4 at `:527` still describes the superseded
   unreachable-device design and is flagged as needing a rewrite.
2. **"The data path is unaffected … the safety net only triggers for path
   resolutions that bypass every hook."** `Local-Sandboxing-on-Windows.md`
   § 5.8 Scope bullet. The first clause is true for forwarded handles; the
   last is false as written — a path the shim _deliberately hands back_ after
   classifying it § 5.2 row 3 (`hooks.rs:973`/`:1102`/`:1183`, logging
   `req=passthrough`) has not bypassed every hook, yet still resolves through
   the map into the adapter. § 5.10 is its own later correction. **Spec
   changed** to match § 5.10, and to state the instrument consequence.
3. **`sandbox.rs:2909-2930` gave a false reason for a correct invariant.** The
   comment asserted the branch-overlay map and the interpose safety net "can
   never be active simultaneously" _because_ the map "is only built for the
   WinFsp-transport spellings". `sandbox.rs:2365` builds it for
   `AgentHarborFsInterpose` too. The code is right (`:2931` gates the safety
   net on `winfsp_overlay_map.is_none()`); the stated reason was wrong, and
   the adjacent "Subst IS the primary isolation mechanism here" now read as
   applying to interpose sessions, contradicting § 5.8. **Comment rewritten.**
4. **The shim believed WinFsp mode has no daemon.**
   `agentharborfs-interpose-shim/src/windows/mod.rs:327-334` vs
   `sandbox.rs:2676` (`needs_interpose_plumbing = agentharborfs_windows_mode
&& …`), which spawns a daemon for both transports. The defensive behaviour
   is still correct; the premise was obsolete. **Comment rewritten.**
5. **T4 had no test; T8 cannot pass.** `AgentHarborFS.status.md:1045` requires
   both; `M24.i` (`:1312`) and `M24.j` (`:1319`) are the only sub-milestones
   with no completion marker, and `Windows-Interpose-Parity.milestones.org`
   contains zero occurrences of `zero-overhead`, `T4` or `max_copy_bytes`.
   T4 is now implemented (below). T8 needs the code fixed first, per
   question 3 — **spec right, code wrong.**
6. **A dangling reference.** `windows/resume_hook.rs:43` cites
   `memory/project_interpose_cygwin_fork_gap.md`, which does not exist
   anywhere in the tree. Minor, but it is the diagnostic narrative for the
   interpose-side Cygwin gap, so its absence costs a reader the evidence.

#### O5 — confirmed, and sharpened

`PROVED`, and I can make the argument stronger than "the host is a separate
process" (which is also true and sufficient):

**Neither setting O4 is about can influence any client's address-space
layout.** From WinFsp's own `FSP_FSCTL_VOLUME_PARAMS`
(`winfsp-sys/winfsp/inc/winfsp/fsctl.h`, as vendored in the `winfsp-rs`
checkout this build uses):

- `:204` — `UINT32 FileInfoTimeout; /* FileInfo/Security/VolumeInfo timeout (millis) */`
- `:221` — `UINT32 FlushAndPurgeOnCleanup:1; /* keeps file off "standby" list */`

The first is a metadata cache lifetime; the second manipulates the system
standby page list. Both sit under the header's `/* kernel-mode flags */` block
(`:216`) and act on the system cache. **Neither reserves, releases or
relocates anything in a client process's user-mode VM**, so they cannot be
guarding a VA-collision mechanism whatever the true cause of the observed
failures is. The host-side comment was also internally inconsistent — it
reasoned about pages "in **our** address space" (the host's) colliding with
"the child's `msys-2.0.dll` remap" (in `bash`).

**One correction to O5's own guess.** O5 infers the real cause is "presumably"
the injected Detours shim DLL, and notes the document is titled for WinFsp
while describing an interpose failure mode. Two facts complicate that:

- The documented _interpose_-side Cygwin failure is a **different** failure:
  Cygwin's `fork_copy` overwrites the Detours entry-point stub so the child's
  `DllMain` never runs, yielding **zero hook coverage** in forked children
  (`windows/resume_hook.rs:15-43` — "every gcc / ld / sh / sed process spawned
  from a bash subshell runs with **zero** AgentHarborFS coverage"). That is a
  coverage loss, not `STATUS_DLL_INIT_FAILED`. The two should not be merged.
- The shim is injected under **both** transports
  (`agentharborfs_windows_mode`, `sandbox.rs`). So "the shim did it" does not
  explain why the failure was attributed to WinFsp — but it does _predict that
  the failure is transport-independent_, which is a clean discriminator.

`INFERRED`: the attribution is unestablished in either direction, because the
mount's presence and the shim's injection have never been varied
independently. The document now says exactly that rather than asserting a
mechanism.

**Settings NOT changed.** Per the instruction not to flip a
correctness-affecting default on the strength of an argument, `file_info_timeout(0)`
and `flush_and_purge_on_cleanup(true)` remain as shipped. What landed instead
is the ability to run the experiment: `AGENTHARBORFS_WINFSP_FILE_INFO_TIMEOUT_MS`
and `AGENTHARBORFS_WINFSP_FLUSH_AND_PURGE_ON_CLEANUP`
(`agentharborfs-winfsp-host/src/main.rs`), defaults unchanged, each announcing
itself on stderr when set. **The experiment itself was not run** — see "Not
done" below.

#### H2 gets a specific, testable mechanism

`PROVED` in source, `INFERRED` as the cause: `FsCore` has a **single global
`nodes: Mutex<HashMap<NodeId, Node>>`** (`agentharborfs-core/src/vfs.rs:427`),
taken by every metadata operation — `getattr`, `lookup`, `readdir`,
`resolve_path`. The struct's own doc comment at `:444-460` records that holding
it across I/O previously produced a "wedge" where "every unrelated operation on
the volume — getattr, lookup, readdir, resolve — queue[s] behind that I/O", and
that this was fixed **for writes** by introducing `stream_write_locks`. The
metadata path was not given the same treatment.

The WinFsp host dispatches callbacks on multiple threads
(`FspFileSystemStartDispatcher`), and a sandboxed build is a process _tree_. So
a single global metadata mutex is a serialization point exactly where O2
measured ~17.4 ms per operation — a figure three orders of magnitude larger
than a WinFsp round trip, which a queueing delay would explain and a fast
user-mode hop would not.

This is now directly measurable: `<name>_ns` includes lock wait, so
`get_security_by_name_ns / get_security_by_name` is the mean time a metadata
callback spends inside the adapter including contention. Two outcomes, two
different fixes: high mean with a low call count points at the lock; low mean
with a high call count points at call _volume_ (O3's Cygwin stat path) and
therefore at `FileInfoTimeout` — which is O4/O5's territory.

#### Incidental defects found while building the instrument

- **`WinFspHost::control_path()` was wrong for a documented-supported input.**
  `WinFspHost::start`'s doc comment states the mount point "must be either a
  drive letter (`"Z:"`) or an empty directory", but `control_path()` was
  `self.mount_point.join(".agentharborfs").join("control")`, and `"Z:"` is a
  _drive-relative_ root — so it produced `Z:.agentharborfs\control`, meaning
  ".agentharborfs under whatever the process's current directory on drive Z:
  happens to be". It resolves correctly by accident (a process that has never
  `cd`'d on Z: has `Z:\` as its per-drive current directory), which is what
  makes it a bad trap: it only breaks once something derives further paths from
  the result. In the first T4 run it did: `mount_root` became `Z:`,
  `exec_path` became `Z:branches\<id>\…`, the derived branch root stayed
  drive-relative, and `nt_device_target_for_win32_path` emitted the malformed
  `\Device\Volume{…}branches\<id>` — no separator. The sandboxed child then
  died at image load with `STATUS_DLL_NOT_FOUND` (0xC0000135), a symptom with
  no visible connection to the cause. Normalized in
  `crates/ah-fs-snapshots/src/winfsp_host.rs`, with the trap explained at the
  call site too. This is the fourth instance in this campaign of a masked
  Windows error code standing in for a lost detail — cf. the
  `ERROR_GEN_FAILURE` pattern.
- **A dangling documentation reference.**
  `agentharborfs-interpose-shim/src/windows/resume_hook.rs:43` cites
  `memory/project_interpose_cygwin_fork_gap.md`; no such file exists anywhere
  in the tree. It is the diagnostic narrative for the interpose-side Cygwin
  fork gap, so its absence costs a reader the evidence for the one Cygwin
  failure that _is_ attributed to the shim.

#### Pre-flight for the O4/O5 experiment (recorded so it is not re-derived)

`PROVED`. `bash scripts/winfsp-rebase-check.sh` on this host:

```
msys-2.0.dll: /usr/bin/msys-2.0.dll
ImageBase:    0x0000000210040000
RESULT: NOT rebased -- ImageBase is inside the Cygwin factory range
```

So this host is susceptible by `Cygwin-Binary-Rebasing.md`'s own criterion —
`msys-2.0.dll` sits at exactly the factory base `0x210040000` that document
names. That matters because it removes the most likely way for the experiment
to be vacuous: a null result cannot be explained away as "this host was already
rebased".

#### Deliverables landed

**1. Mount-side observability** —
`crates/agentharborfs-winfsp-host/src/op_counters.rs` (new).

Before this the adapter had **no counter of any kind and no environment knob at
all** (`PROVED`: zero `std::env::var`/`var_os` reads in its 4,500-line `main.rs`).
`Local-Sandboxing-on-Windows.md` § 21 has required "forwarded-handle vs
hidden-mount fallback rates" since it was written.

All 20 `FileSystemContext` entry points now carry:

- a **count**, split where the callback can tell `*_passthrough`
  (`ResolvedPath::BranchPassthrough` — traffic the § 5.8 device map dragged in)
  from `*_overlay` (workspace/branch traffic);
- a **`<name>_ns` latency accumulator**, because the quotient is the number
  that matters. A workload figure like O2's 18 ms cannot distinguish one
  expensive call from forty cheap ones; count ÷ time can;
- a `*_watched` variant keyed on `AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH`,
  attributing operations to a single path — required for T4, below.

Enabled by `AGENTHARBORFS_WINFSP_OP_COUNTERS=<file>`. A 100 ms publisher thread
rewrites the snapshot via temp-file + rename, and each snapshot carries a
monotonic `seq` so a reader can **prove** quiescence rather than sleeping and
hoping. Disabled — the production default — the hot path is one relaxed
`AtomicBool` load and no clock read.

Shim-side the equivalent already existed in raw form (`req=FdOpen` vs
`req=passthrough` in the per-hook log, `windows/log.rs:690`), which is what
§ 5.10's analysis was derived from; the T4 test summarizes both sides together.

**2. T4** —
`e2e_windows_sandbox_interpose_t4_zero_overhead_no_adapter_data_callbacks` in
`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, workload in
`crates/ah-cli/src/bin/t4_zero_overhead_probe.rs` (open → write → read → mmap
of a 32 MiB file, byte-verified through both `ReadFile` and a mapped view; the
mmap leg matters most because section page-in has no user-mode call the shim
could intercept, so a handle backed by the volume cannot hide).

Under the corrected framing T4 is **an instrument-cleanliness check**, not a
product regression detector: if the adapter serves a shimmed process's file
data, interpose is measuring the WinFsp path and the `FsCore`-versus-transport
split is unavailable.

The assertion is **exactly zero** adapter read/write callbacks _for the file
under test_, with three anti-vacuity guards (every `T4_*` marker present; at
least one `req=FdOpen` naming the file in the shim log; the adapter's aggregate
`open` count grew). **It passes** — see the T4 result section above. It is deliberately per-file rather than global: § 5.8's
whole-drive redirect means the adapter legitimately serves the sandboxed tree's
own image loads and DLL page-ins, and O3 measured ~200 WinFsp operations for a
single `gcc.exe` from exactly that source. _(2026-09-23: mostly not from that
source — from the shim's own classifier; the per-file design is still right.)_ A global assertion would fail for a
reason T4 is not about, and the pressure would then be to soften it into a
threshold.

**3. Terminology sweep.** The root cause of the original mis-framing was a
half-corrected spec: `Local-Sandboxing-on-Windows.md` named WinFsp ten times
and never once as the shipping transport — only as "hidden", "fallback",
"exists only for correctness" — with the two corrective sentences 250 lines
downstream of the misleading architecture summary at `:53`. Fixed as a sweep,
not spot-fixes:

- **New `Local-Sandboxing-on-Windows.md` § 1.1** — the canonical statement of
  the two orthogonal axes (`--sandbox-mode` vs `--fs-snapshots`), which
  transport ships, what interpose is for, and that neither is a fallback for
  the other. Every other fix links here. This statement previously existed
  **only in `docs/`**, which is why grepping `specs/` produced the wrong
  answer.
- **Scope markers on every KBP-fallback sentence.** The grammatical source of
  the ambiguity was "falls back … for that process/file" — the `process` half
  reads as a per-process transport switch. Corrected in
  `AgentHarborFS-Core.md:54`, `AgentHarborFS-Control-Messages.md:34`,
  `AgentHarborFS.md` (×2), `AgentHarborFS.status.md` (×2), and
  `Local-Sandboxing-on-Windows.md` (×5), each now citing T8 as the bounded
  case. `Windows-FS-Hooks.md:108`'s "for a specific file" was already right
  and was used as the model.
- **Ranking text rebalanced.** `AgentHarborFS.md`'s "KBP (default)" vs
  "Interpose (zero-overhead)" table read as a ranking in interpose's favour;
  both it and `Windows-FS-Hooks.md`'s unqualified performance claim now say
  that "zero-overhead" is about _bulk data I/O only_ and that path-level
  operations are IPC round-trips and slower than the adapter's.
- **Three factually wrong statements fixed**, not just reworded:
  `docs/Component-Architecture.md:623`/`:651` claimed
  `agentharborfs-interpose-shim` is **macOS-only** (it has a whole Windows
  parity initiative); `CLI.md:75` said interpose is "macOS and Linux";
  `FS-Snapshots-Overview.md:250`/`:271` said Windows has **no daemon**, which
  is false for an interpose session — and `bench/ah_bench.py:3608` quoted that
  line as spec authority and hard-coded it.
- **Bench terminology.** `bench-nim-bootstrap.sh`'s header described the whole
  matrix as "WinFSP-backed" although the same script runs the interpose cells;
  `check-workspace-isolation.sh` used "the WinFSP-passthrough regression" as a
  generic name for an AgentHarborFS leak class and showed `agentharborfs-fuse`
  in Windows examples; `winfsp-cygwin-fork-repro.sh` told the reader to pass
  `--fs-snapshots agentharborfs-fuse` to get a WinFsp mount. All corrected,
  plus a note in the `Justfile` bench-matrix comment that the two AgentHarborFS
  arms are not two product options being priced against each other.
- **`Cygwin-Binary-Rebasing.md`** retitled off "for the WinFsp Overlay", with
  the impossible mechanism kept verbatim but clearly marked superseded (two
  other places in the tree were written against that text and a reader tracing
  them needs to find it) and a `## Correction (2026-09-16)` section giving the
  three reasons, the discriminating experiment, and the env vars to run it.

**How the sweep was bounded, and what it deliberately leaves.** Searched
case-insensitively across all of `specs/` (including the 106 KB
`AgentHarborFS.status.md` and the 224 KB
`Windows-Interpose-Parity.milestones.org`), `docs/`, `bench/` (scripts,
`ah_bench.py`, `projects.toml`, READMEs), the `Justfile`, and the Windows
source comments, for: `interpose`, `KBP`, `fallback`, `winfsp`, `forward`,
`primary`, `zero-overhead`. Every hit was sorted into (a) ranks the
transports, (b) ambiguous fallback _scope_, (c) the `--sandbox-mode` vs
`--fs-snapshots` axis confusion, (d) bench terminology.

A closing grep for the residual phrasings
(`hidden .*winfsp .*mount`, `winfsp.*fallback mounts?`,
`fall ?back to .*winfsp`) now returns **only** sentences that carry an explicit
scope marker plus a link to § 1.1 — so the specific failure mode that started
this (an agent grepping one line and concluding the transports are ranked) no
longer has a fragment to land on. `INFERRED` that it is self-consistent: it is
grep-complete for those terms, not proof that no other phrasing misleads.

Knowingly left alone, with reasons:

- **The superseded mechanism text in `Cygwin-Binary-Rebasing.md`** is retained
  verbatim under a "SUPERSEDED" banner rather than deleted, because the
  `agentharborfs-winfsp-host` `VolumeParams` comment and O4 were both written
  against it and a reader tracing either needs to find the source.
- **`Windows-Interpose-Parity.milestones.org` M4 (`:527`)** still describes the
  pre-2026-07-30 unreachable-device safety net. Amended by note at the top of
  the file rather than rewritten: it is a milestone record, and rewriting
  historical milestone bodies is a bigger editorial decision than this entry
  should make.
- **`bench/analyze.py` and the report/HTML layer** have no notion of
  "transport", so a report still presents `sandbox-agentharborfs-winfsp` and
  `sandbox-agentharborfs-interpose` as peer cells on one axis. The `Justfile`
  and `ah_bench.py` comments now say they are not peers as products, but the
  _rendered output_ does not. Fixing that is a presentation change with its own
  review surface.
- **`_FS_PROVIDER_ALIASES` in `bench/ah_bench.py`** still normalizes the WinFsp
  spelling to the FUSE one for `BenchConfig.name`, so a cell's identity through
  `analyze.py` is the FUSE one while its label says WinFSP. Documented in place
  as the mechanism by which a cell has previously been reported under the wrong
  transport; not changed, because the aliasing is load-bearing for
  cross-platform matrix invocations.

#### The O4/O5 experiment: run, and the documented failure did not reproduce

`PROVED` (a negative result, recorded as such). Four arms, plus an off-mount
control. Every arm: a **fresh** `agentharborfs-winfsp-host` on its own drive
letter, `bash` launched with its CWD on the mount, and **no interpose shim
injected** — plain `bash`, not `ah agent sandbox`, which is the variable the
experiment exists to hold out. Host `msys-2.0.dll` at the factory ImageBase
(see the pre-flight above), so the host is susceptible by the document's own
criterion.

| arm     | CWD                                             | `file_info_timeout` | `flush_and_purge_on_cleanup` | fresh `bash` launches that failed | repo fork reproducer (96 forks) |
| ------- | ----------------------------------------------- | ------------------- | ---------------------------- | --------------------------------- | ------------------------------- |
| A       | mount root                                      | `0` (shipped)       | `true` (shipped)             | **0 / 20**                        | `FORK_FAILURES=0`               |
| B       | mount root                                      | `1000`              | `false`                      | **0 / 20**                        | `FORK_FAILURES=0`               |
| C       | **default branch** `\branches\0000000000000000` | `0` (shipped)       | `true` (shipped)             | **0 / 20**                        | `FORK_FAILURES=0`               |
| D       | **default branch**                              | `1000`              | `false`                      | **0 / 20**                        | `FORK_FAILURES=0`               |
| control | not on any WinFsp mount                         | —                   | —                            | 0 / 20                            | —                               |

Each "launch" is a fresh `bash -c 'x=$(uname -s); …'` with CWD on the mount —
one fork immediately after launch, which is exactly the minimal case
`Cygwin-Binary-Rebasing.md` names. The reproducer is the repo's own
`bench/scripts/winfsp-cygwin-fork-repro.sh` (16 single forks + 16 three-stage
pipelines + 64 sequential subshells = 96 forks per run). Overrides were
confirmed to have taken effect from the host's own stderr banner in every arm.

**What this shows.** The document states the collision "is present for ~70 % of
bash launches" on a cold WinFsp mount. 0/20 rejects a 70 % per-launch rate at
p ≈ 3.5 × 10⁻¹¹. So **the documented observation does not reproduce in the
configuration the document describes**, including with CWD inside a real
overlay branch directory, under either setting. Relaxing the two settings did
not reintroduce anything.

That is consistent with — and independent evidence for — O5's proof that
`FileInfoTimeout` and `FlushAndPurgeOnCleanup` cannot influence a client
process's address-space layout in the first place.

**What it does not show, and why the defaults were left alone.** The failure
has only ever been _observed_ in sessions that also had the Detours shim
injected and the § 5.8 device map installed. This experiment deliberately
removed both, so a null result cannot distinguish "the settings are
unnecessary" from "this configuration was never susceptible". Flipping a
correctness-affecting default on a null result would be the same class of
mistake as the impossible mechanism that put it there.

**The narrowest experiment that finishes this**: run the same four arms **with
the shim injected** (a real `ah agent sandbox --fs-snapshots agentharborfs`
session running the same reproducer), varying the two settings. Two outcomes,
both decisive:

- failure appears and is _insensitive_ to the settings ⇒ the settings guard
  nothing, the cause is the injected DLL, and O4's 22–33 % of the **shipping**
  transport's metadata overhead is recoverable;
- failure appears and _is_ sensitive to them ⇒ the mechanism is real but
  mis-explained, and the explanation still needs replacing.

The prerequisite is getting the overrides into the host that
`ah agent sandbox` uses, which today joins a pre-existing shared mount if one
is running; either tear that host down first or teach the launcher to pass the
knobs through.

#### Two blockers found while trying to run it

- **`ah branch create` is broken on this host**, for a reason unrelated to
  anything here: `failed to open resource-intent ledger: Migration error:
migration 20260903000001 was previously applied but is missing in the
resolved migrations`. It is a stale local SQLite ledger versus the current
  migration set. Not touched — it is the developer's real local state. It is
  why arms C/D use the host's **default** branch (`\branches\0000000000000000`,
  which a fresh mount always exposes) instead of a freshly created one.
- **`agentharborfs-control-cli` cannot help on Windows**: its `main` is
  `#[cfg(unix)]` (it speaks the FUSE ioctl), so there is no CLI path to the
  WinFsp control plane. Anything needing a branch on Windows has to go through
  the provider inside `ah`.

#### T4 result: PASSES

`PROVED`, three consecutive runs with consistent counters. For the 32 MiB file
under test:

```
read_watched=0   write_watched=0   open_watched=0
req=FdOpen for `t4-zero-overhead-<n>.bin` = 4      (forwarding really ran)
open=342  (non-vacuity: the adapter was live and serving)
```

The adapter served **zero** read and write callbacks for the file — it never
even opened it. `fd_open` → `DuplicateHandle` handed the shim a real NTFS
handle on the daemon's backstore and the kernel served the whole
open→write→read→**mmap** chain on it, with the mapped-view verification
passing. T4's assertion is met exactly, not within a tolerance.

**So the instrument is clean where it matters most and dirty everywhere else.**
Bulk data I/O on a forwarded handle genuinely bypasses the adapter (T4). But
76 % of the adapter's _time_ in the very same session went on pass-through
traffic the device map dragged in. Both halves of that sentence are now
measured, and together they are the H1 answer: interpose mode's **data** path is
what the specs describe; its surrounding **metadata and image-load** traffic is
not, and that is what O1–O2 were measuring.

Getting the two fixes needed to make T4 run at all took three attempts and both
turned out to be real defects — see "Incidental defects" above. Neither had
anything to do with the property under test, which is the usual shape of this
campaign: on Windows the first failure you see is almost never the one you are
looking for.

#### Not done, and why

- **No absolute wall-clock benchmark was taken**, because foreign CPU load was
  present and unmatched for the whole session (see the machine-state note at
  the top). Every headline number above is a count or a same-run ratio.
- **The O4/O5 experiment was run, but one variable is still held out** — see
  the next section. The **settings were left exactly as shipped**, which is the
  right outcome given what the run does and does not show.

#### Regression check on the whole Windows sandbox suite

`PROVED`. `just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows`
(the §5.7 canonical isolation detector lives in this binary, so it is the right
gate for a change that touches the WinFsp host spawn):

```
Summary [ 881.204s] 36 tests run: 35 passed, 1 timed out, 0 skipped
TIMEOUT [ 720.026s] e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises
```

The one timeout is **contention, not a regression**, and that was checked
rather than assumed. Re-run alone on the same tree:

```
test result: ok. 1 passed ... finished in 512.74s
Summary [ 512.806s] 1 test run: 1 passed (1 slow), 35 skipped
```

512.7 s sits inside the 426 / 496 / 522 / 555 / 584 s band this test has
measured across recent runs — it is the `csources_v3` fetch plus full MinGW
build, and it legitimately lives close to its 720 s budget with the ±25 %
spread hazard 1 describes. During the full-suite run the host was at ~88–97 %
CPU with two foreign Cargo consumers plus the suite's own 49 concurrent
sandbox processes. **The budget was not raised.**

Corroborating that it cannot be a regression from this work: `git diff` on
`crates/ah-cli/src/sandbox.rs` and
`crates/agentharborfs-interpose-shim/src/windows/mod.rs` is **comment-only**
(verified by filtering the diff to non-comment lines — zero remain), and the
only non-additive change in `agentharborfs-winfsp-host/src/main.rs` is the two
`VolumeParams` setters becoming function calls whose defaults are byte-identical
to the literals they replaced (`0` and `true`).

#### New measurement hazards (fold these into the Measurement hazards list)

Both cost real time in this session and neither is in the list yet.

1. **`just test-rust-package-focused` and a plain `cargo build` thrash each
   other's fingerprints.** The recipe runs with
   `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`; a bare
   `cargo build -p …` does not. Alternating between them invalidates the
   whole dependency graph each way, which here meant a ~7-minute `-j 1`
   rebuild of everything downstream of `ah-fs-snapshots` _every single time_
   — four of them. Pick one invocation style for a whole debugging session,
   and if you must build directly, export the same two variables.
2. **The disk hit 0 bytes again (fifth time), and the trigger was
   `cargo clippy --workspace --all-targets`.** It surfaced exactly as
   hazard 5 predicts — not as "disk full" but as
   `failed to write query cache … (os error 112)`,
   `couldn't create a temp dir`, and a scatter of
   `could not compile <crate> (test "…")` lines that read like real
   compile errors. `target/debug/incremental` was **38.3 GB**; deleting it
   recovered 30.9 GB. Do not run workspace-wide `--all-targets` clippy on
   this host; scope it to the crates you changed.

#### Other pre-existing breakage noticed in passing

Not caused by this work, not fixed here, recorded so the next person does not
re-diagnose it:

- `cargo clippy` fails on **two pre-existing lints in the `platform/`
  submodule**, which this work never touched (`git status --porcelain platform`
  is empty):
  `platform/crates/ah-platform-api/tests/tpwi_m1_api_contract.rs:93` —
  `use of a disallowed method std::io::_eprint`, and
  `platform/crates/ah-platform-api/src/third_party/contract/frames.rs:680` —
  `very complex type used`. Clippy is clean on everything this entry changed
  (`agentharborfs-winfsp-host`, `ah-fs-snapshots`, and `ah-cli`'s
  `t4_zero_overhead_probe` / `sandbox_workspace_agentharborfs_windows`
  targets), so `prek run clippy` will fail on this tree for reasons unrelated
  to it until those two are fixed.
- `.cspell-words.txt` exists but is **not referenced** by `.cspell.json`,
  whose inline `words` array is the authoritative list. A word added to the
  `.txt` has no effect — an easy trap when a spell-check hook fails.

#### Proposed next steps, explicitly as proposals

Roughly in value order. None of these is implemented here; (2) and (3) are
_partly_ measured above and the entries say what is left.

1. **Get the missing `FsCore`-only cell.** In-workspace metadata + spawn
   micro-benchmark, `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`, contention-matched.
   This is the campaign's central number and nothing else substitutes for it.
2. **Confirm the ~440-calls-per-`test -f` estimate on the real workload.** The
   per-call cost is now known (~41 µs) and the conclusion — that the target is
   call _count_, not adapter speed — follows from dividing two measurements
   taken on different workloads. Re-run O2's out-of-workspace probe with
   `AGENTHARBORFS_WINFSP_OP_COUNTERS` set and read the count directly. This
   also exposes whether `FsCore`'s global `nodes` mutex contends under a
   process tree, which the single-process T4 session could not show.
3. **Finish the O4/O5 experiment with the shim injected.** The no-shim arms are
   done and null (above); the shim is the one variable left. Arguably the best
   value per hour of anything on this list, and cheaper than (1): 22–33 % of the **shipping** transport's
   metadata overhead is currently being paid for a mechanism that cannot occur
   as described, and `FileInfoTimeout` is also the most promising lever against
   the call-count problem in (2) — the same setting attacks both.
4. **Put the interpose backstore on the workspace's volume** (small, safe, and
   it also helps the shipping transport via `backstore_base_dir`). Today
   reflink cannot fire for any workspace whose volume differs from
   `%LOCALAPPDATA%`'s. Measurable with
   `agentharborfs_core::copy_up_stats::reflink_count()`.
5. **Make `fd_open_windows_resolve` implement the specified decline ladder**
   (reflink → bounded copy → `FORWARDING_UNAVAILABLE`) so T8 becomes
   implementable and a >64 MiB first open stops being an `EIO`.
6. **Scope the device map, or scope what it catches.** The redirect is correct
   and must not be reverted — it closed a real isolation failure. But it is
   a whole-drive primitive being used for a subtree-shaped policy, and R3
   already refuted the user-space respelling answer. Given the corrected
   framing this is _lower_ priority than it looked: the shipping transport
   needs that mount in the path anyway. Its real cost is to the instrument,
   and `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` already buys a clean instrument
   for measurement purposes.

#### Where I may be wrong

Stated so the next reader can check rather than inherit:

- The per-callback mean latencies (~41 µs) come from a single-process session
  on a contended host. They are the right order of magnitude for a WinFsp round
  trip, which is the load-bearing point, but they are not a benchmark and they
  cannot show lock contention under a process tree.
- The ~440-adapter-calls-per-`test -f` figure divides O2's workload timing by
  T4's per-call latency — two different workloads. The order of magnitude is
  safe; the number is not. Item (2) in the proposals measures it directly.
- O5's attribution of the Cygwin fork failure to the injected shim remains
  unestablished. I have argued _against_ accepting it without the experiment,
  because the shim is injected under both transports and the documented
  interpose-side Cygwin failure is a different one.

---

### 2026-09-17 — Interpose mode becomes a mode; the Windows copy-up ladder becomes real

**Machine state for everything below.** Windows 11 Pro 26200. Workspace on
`D:` — **ReFS, and `fsutil devdrv query D:` reports "This is a trusted
developer volume"**, i.e. a Windows 11 **Dev Drive** (2.0 TB; 103–124 GB free
through the session). `%TEMP%` / `%LOCALAPPDATA%` on `C:` (**NTFS**). Note the
harness itself redirects `TMPDIR`/`TEMP` to `D:/ah-temp/…`
(`scripts/rust-test-binary-env.sh`), i.e. onto the **workspace** volume — see
new hazard 8, it silently inverted an ablation's premise.

Foreign load was present and **not** matched across configurations. Two
separate other projects ran throughout:
`D:\ah-codex-targets\baseline-acceptance-round10-install-root` (its own
`cargo` / `rustc` / `cargo-nextest`, confirmed by command line), and
`D:\ah\repro-support\active-proxy-campaign-20260916`, which **owned a live
`agentharborfs-winfsp-host.exe` on the shared per-user mount point**
(`C:\Users\zahary\AppData\Local\AgentHarbor\agentharborfs`) pinned to its own
`--workspace-root`. `Win32_Processor` load sampled at 74–100 %.

**No absolute wall-clock figure is reported in this entry, deliberately.**
Every headline number is an **operation count** or a **same-run ratio** — both
immune to CPU contention. The one place bytes-of-free-space appear, the reading
is settle-polled and paired against its own control.

---

#### Task 1 — interpose mode now _is_ a mode on Windows

##### The defect, restated because the fix is shaped by it

`PROVED`. `crates/ah-fs-snapshots/src/agentharborfs.rs` gated its
mode-dispatch block to `#[cfg(any(target_os = "macos", target_os = "linux"))]`.
The Windows block therefore ran for **every** mode and **never read
`self.mode`**: it called `ensure_process_winfsp_host` unconditionally and
returned an `exec_path` inside `<mount>\branches\<id>\…`. `--fs-snapshots
agentharborfs-interpose` produced a `PreparedWorkspace` identical in shape to
`--fs-snapshots agentharborfs`.

Meanwhile `ah-cli`'s `sandbox.rs` **did** read the environment
(`interpose_device_map_enabled()`), so the two halves of one decision lived in
two files and could only agree by accident — and they did not: with
`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` the launcher installed no redirect while
the provider still spawned a host, created a branch, and left a second `FsCore`
with an upper layer disjoint from the one serving the forwarded handles.

##### The design chosen, and the tension resolved explicitly

The tension is real and no Windows primitive dissolves it: **a DOS device map
redirects a whole drive _letter_, never a _subtree_**, so the § 5.8 safety net
necessarily taxes all out-of-workspace traffic on the workspace's drive. R3
already refuted the user-space respelling answer and O3 explains why.

What I did **not** do, and why:

- **Not** flip the default posture. Turning the net off by default would make
  `windows_sandbox_agentharborfs_interpose_does_not_leak_writes` and
  `e2e_windows_sandbox_interpose_no_safety_net_still_isolates` the _same test_
  — i.e. narrow existing coverage — and would remove the only line of defence
  behind a shim whose Cygwin-`fork()` hole is still open
  (`windows/resume_hook.rs`'s fix is `#![allow(dead_code)]`, by its own
  admission, "because we discovered empirically that MSYS2 bash spawns its
  children WITHOUT a CREATE_SUSPENDED + ResumeThread sync round-trip").
- **Not** attempt either kernel-level scoping idea I considered: making `\??\D:`
  an object _directory_ whose entries are per-top-level-name symlinks (the
  object manager would then resolve out-of-workspace names straight to the host
  volume), or emitting reparse points from the adapter for those names. Both
  genuinely scope the redirect to a subtree. Both also change behaviour for the
  **shipping** transport, and the second removes adapter mediation — and
  therefore blacklist enforcement — for whole out-of-workspace subtrees.
  Recorded as proposals, not attempted.

What I did: **"install them only when something actually needs them," applied
precisely.**

1. Windows dispatches on `self.effective_mode()` exactly as macOS/Linux do.
   `Auto`/`Fuse` → `prepare_windows_winfsp_workspace` (today's behaviour, moved
   verbatim). `Interpose` → `prepare_windows_interpose_workspace`. `FSKit` → an
   explicit error instead of silently landing on WinFsp.
2. An interpose session mounts a WinFsp volume **iff** it installs the device
   map, because the mount has exactly two jobs in interpose mode and both are
   predicated on the map: it is the redirect's target, and it is where the T8
   per-file fallback opens a declined file. The decision now lives in one
   function, `ah_fs_snapshots::windows_interpose_safety_net_enabled`, consulted
   by **both** the provider and the launcher.
3. With the net off, `exec_path` is the **real workspace path**, no branch is
   created, no host is spawned, and the cleanup token is a distinct
   `agentharborfs:interpose-direct:` shape that `cleanup()` correctly treats as
   having nothing to tear down.
4. The posture is announced: the provider emits a `tracing::warn!` naming the
   consequence in plain words whenever the override is honoured.

**Isolation consequence, in plain words.** The default (net ON) posture is
**unchanged**. In the opt-in net-OFF posture there is no second line of
defence: a syscall that escapes the shim's hook coverage reaches the **host
workspace** directly instead of landing in the session's overlay. That is a
reduction in defence-in-depth, and it is now a documented **mode property** —
`Local-Sandboxing-on-Windows.md` § 5.8 states it,
`AgentHarborFsProvider::prepare_windows_interpose_workspace`'s doc comment
states it, and the session logs it. Spec basis for that posture being
permissible at all: `Local-Sandboxing-on-Windows.md:303` ("subst is NOT the
primary isolation mechanism in `agentharborfs-interpose` mode — the shim's hook
coverage is"), with `e2e_windows_sandbox_interpose_no_safety_net_still_isolates`
as standing evidence that the hooks hold for the leak-test workload.

##### The measurement

`PROVED`. Both arms in **one run against one dedicated host**, so the
comparison is contention-matched by construction
(`e2e_windows_sandbox_interpose_safety_net_off_bypasses_the_adapter_entirely`).
Identical in-workspace shell workload (create → `test -f` → `cat` → `ls`), two
runs:

| interpose session                      | adapter operations      | pass-through share of split-capable callbacks' **time** |
| -------------------------------------- | ----------------------- | ------------------------------------------------------- |
| safety net **ON** (production default) | **33 145** / **33 066** | **90.2 %** / **88.3 %**                                 |
| safety net **OFF** (clean instrument)  | **0** / **0**           | n/a — there is no adapter                               |

So the pass-through share of adapter time in an interpose session moves
**≈ 90 % → not-applicable**, because the adapter is now _absent_ rather than
idle. The 2026-09-16 entry's 76 % was measured on the T4 probe workload; a
shell workload concentrates even harder on pass-through, which is the same
conclusion with a bigger number.

`33 145 → 0` is the honest way to state Task 1's effect: the default posture's
cost is **unchanged by design**, and the configuration that was already
available as an env flag now costs nothing at all instead of costing a host
process, a branch, and a second `FsCore`.

##### A regression I introduced, and what it teaches

`PROVED`, caught by the existing suite, fixed, and worth recording because the
proxy it exposed is the kind that holds by accident for years.

`sandbox.rs` computed `needs_interpose_plumbing = agentharborfs_windows_mode
&& workspace_path != prepared_workspace.exec_path`, using "the workspace is not
where the child will run" as a proxy for "the shim has to redirect". That held
only because the Windows provider _always_ returned an `exec_path` inside the
mount. The moment interpose mode stopped mounting a volume it did not need, the
inequality went false, the daemon was never spawned, the shim came up with
`pipe=<unset> workdir=<unset>`, every hook fell through to NTFS, and
`e2e_windows_sandbox_interpose_no_safety_net_still_isolates` reported a write
leaking to the host workspace within 0.24 s.

The real invariant does not mention paths: on Windows the injected shim **is**
the redirection mechanism for every AgentHarborFS transport, so every such
session needs the daemon and the `AGENTHARBORFS_INTERPOSE_*` environment.
`needs_interpose_plumbing` is now just `agentharborfs_windows_mode`.

##### Where the "0" came from, and one measurement bug

The first run of that test reported **8** operations, not 0 — all `*_overlay`,
none `*_passthrough`: one `open`, two `get_file_info`, two `get_volume_info`, a
`cleanup` and a `close`. That is the **host's own readiness probe** of
`<mount>\.agentharborfs\control`, attributed to Arm A because the counters
publisher rewrites its snapshot only every 100 ms, so a baseline taken
immediately after `WinFspHost::start_with_args` returns can still describe a
moment before the probe. Fixed by taking the baseline from
`read_op_counters_quiesced`. Recorded because it is this campaign's own hazard
in miniature: **the number was real; the thing it measured was not what it was
attributed to.**

---

#### Task 2 — the ladder, the backstore's volume, and a clone that wasn't

Three defects, each of which hid the next.

##### 2a. The specified ladder was not implemented (spec right, code wrong)

`PROVED`. `FsCore::fd_open_windows_resolve` had one size gate returning
`FsError::Unsupported` → `EIO`, and never consulted reflink.
`AgentHarborFS-Core.md` § "Interpose / FD forwarding control-plane" specifies
**clone → bounded copy → decline with `FORWARDING_UNAVAILABLE`**.

Implemented as `FsCore::fd_open_copy_up`, with three properties spelled out at
the call site because each is easy to get wrong:

1. **Clone is tried first and is size-independent.** Its cost is O(metadata),
   so `interpose.max_copy_bytes` — a budget on copied _bytes_ — must not gate
   it. The old single size gate did exactly that.
2. **A clone refusal is not an error.** `ReflinkError::Unsupported` (wrong
   filesystem) and `NotEligible` (right filesystem, wrong files: cross-volume,
   ref-count cap, integrity-stream mismatch) both mean "next rung". Only `Io` is
   a failure.
3. **The decline is a distinct outcome.** New `FsError::ForwardingUnavailable`,
   carried on its own wire errno.

`interpose.require_reflink` is now honoured on Windows too ("Forwarding
Declined (Policy)"), reaching parity with the Unix ladder, which has checked it
since it was written.

**Errno choice, and a collision caught by a test rather than in production.**
The obvious value is `ENOTSUP`/`EOPNOTSUPP` (95) — but
`agentharborfs-daemon`'s `fs_error_to_errno` already maps
`FsError::Unsupported` to 95, and sharing it would let an unrelated failure be
read as "forwarding declined for this file" and be silently routed to the
mount. The constant is therefore `EREMOTE` (66) — "object is remote", which
reads correctly for _this file is reachable, but through the mounted volume
rather than through a forwarded handle_. It lives in `agentharborfs-proto`
because it is a contract between two processes, and
`forwarding_unavailable_errno_is_unique` pins the uniqueness so a future
`FsError` variant cannot quietly collide with it.

##### 2b. The backstore was placed where reflink could never fire

`PROVED` in source and by measurement. `backstore_base_dir()` always resolved
to the **user-profile volume**; every clone primitive is intra-volume
(`FSCTL_DUPLICATE_EXTENTS_TO_FILE` → `ERROR_NOT_SAME_DEVICE`, per
<https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_duplicate_extents_to_file>;
`FICLONE` → `EXDEV`; `clonefile` → `EXDEV`). On this host that is _two_
independent reasons at once: wrong volume **and** wrong filesystem (workspace on
ReFS `D:`, backstores on NTFS `C:`). The interpose daemon's own backstore was
worse still — a bare `tempfile::tempdir()`, i.e. `%TEMP%`.

`agentharborfs_core::config::backstore_placement_for_workspace` now returns
`BackstorePlacement { base, clone_capable, reason }`:

1. `AH_AGENTHARBORFS_BACKSTORE_BASE` still wins — but `clone_capable` reports
   the **truth** about that location rather than assuming it.
2. Otherwise, if the **workspace's volume** supports block cloning, the base is
   `<volume-root>\AgentHarbor\agentharborfs-backstores`.
3. Otherwise the per-user cache directory, with the reason recorded.

The choice is `tracing::info!`-announced once per workspace, because a backstore
that silently cannot clone is a 100× copy-up regression that looks like nothing
at all. Detection is a new `reflink::volume_supports_block_clone(path)` — one
`GetVolumeInformationW` against the volume root, which unlike
`supports_reflink_cached` does **not** require the directory to exist, because
placement by definition runs before it is created. Windows-only by design: on
Linux/macOS the workspace and the per-user cache commonly share one filesystem
already, there is no cheap per-filesystem capability query, and moving the tree
would change teardown/GC assumptions for no measured gain. Nothing outside
`config.rs` hardcodes the base path (grep-verified), so teardown/GC is
unaffected; the interpose session's backstore is still a `TempDir`, now created
_inside_ the chosen base.

##### 2c. `try_reflink_windows` reported success while consuming a full copy

`PROVED`, and this is the defect that made the other two look fixed when they
were not. With 2a and 2b in place, `copy_up_stats::reflink_count()` said the
clone rung had fired — and the volume's free space had dropped by exactly the
file size.

Three-point measurement inside the FSCTL path, 64 MiB source, ReFS Dev Drive:

```
free at entry             116_159_234_048
after SetEndOfFile        116_092_125_184    (−67_108_864 — the whole file)
after the FSCTL           116_092_092_416    (−32_768 more)
```

The FSCTL itself cost ~8 clusters — a real clone — while **pre-sizing the
destination cost a full copy's worth of allocation**. MSDN requires the
destination to be sized before the FSCTL, and on ReFS extending a _non-sparse_
file physically allocates the range; the FSCTL then maps shared extents over it
without returning what was allocated. Fixed by issuing
[`FSCTL_SET_SPARSE`](https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_set_sparse)
on the destination before sizing it, and clearing it afterwards (verified not to
re-allocate) so copy-up does not hand interposed applications files carrying
`FILE_ATTRIBUTE_SPARSE_FILE`.

**Controls establishing that the measurement is sound**, same volume, same
64 MiB payload:

| operation                                                     | volume free-space delta |
| ------------------------------------------------------------- | ----------------------- |
| fresh write                                                   | **128.0 MB** (≈ 2×)     |
| genuine byte copy (`ReadAllBytes` + `WriteAllBytes`)          | **128.0 MB**            |
| `Copy-Item` (CopyFileEx — ReFS accelerated copy, i.e. clones) | **0.1 MB**              |
| `try_reflink` **before** the sparse fix                       | **64.0 MB**             |
| `try_reflink` **after** the sparse fix                        | **< 8 MB** (assertion)  |

The 2× on a fresh write is a property of this volume, which is why the
assertion uses a ratio rather than an absolute.

Two notes for anyone repeating this:

- **`fsutil` cannot prove a block clone on ReFS.** `fsutil file layout` refuses
  ("A local NTFS volume is required for this operation"); `fsutil file
queryExtents` returns `LCN: 0xffffffffffffffff` for every extent — ReFS does
  not expose logical cluster numbers, so comparing LCNs between source and
  clone, the obvious proof, is unavailable. Volume free space is the witness
  that works.
- **`std::fs::copy` is `CopyFileExW`, which on a ReFS Dev Drive block-clones by
  itself.** On such a host even the _bounded copy_ rung is already O(metadata),
  so "the clone rung fired" cannot be inferred from a fast copy-up.
  `copy_up_stats`' two counters are what distinguish them.

##### 2d. Proof that a clone, not a copy, occurred

`fd_open_clones_an_over_threshold_file_and_the_clone_shares_blocks` opens a
64 MiB lower-only file whose size is **64× `max_copy_bytes`** and asserts three
independent things:

1. the open **succeeds** (under the shipped code this was
   `FsError::Unsupported` → `EIO`, because the only gate was the size check);
2. `copy_up_stats::reflink_count() == 1` **and** `byte_copy_count() == 0` — our
   code took rung 1;
3. the volume's **free space did not move** (ceiling: one eighth of the
   payload) — the filesystem really shared the extents.

Without (3), (2) proves only that we _called_ the clone helper — which is
exactly the trap 2c was. A second, lower-level test
(`reflink::tests::windows_block_clone_consumes_no_additional_allocation`)
asserts the same free-space property directly on `try_reflink`, pinning the
primitive independently of the ladder.

##### 2e. T8 is implemented on Windows, for the first time

T8 needs the shim to open a _declined_ file through the mount. On Windows it
does so **without respelling the path**: with the § 5.8 device map installed,
passing the original call through to the unhooked API resolves it through
`\??\<drive>` into the AgentHarborFS branch. The call is unhooked; the namespace
is AgentHarborFS's, not the host's — which is what makes it legal under the
"never fall back to real syscalls" invariant.

That equivalence holds **only while the map is installed**, so the gate is the
security property, and it fails closed on evidence rather than on a promise:
the launcher hands over the drive it redirected and the NT target it redirected
it to, **only** when it actually installed the map, and before its first
fallback the shim calls `QueryDosDeviceW` — which resolves against the
_calling_ process's device map — and requires an **exact** match (a prefix
match would accept a different session's branch, or the volume root where the
workspace subtree is not CoW-isolated at all). Implementation:
`agentharborfs-interpose-shim/src/windows/kbp_fallback.rs`.

`e2e_windows_sandbox_interpose_t8_declined_forwarding_falls_back_to_the_mount`
passes with three witnesses: correct bytes (length plus both ends),
`req=KbpFallback=3` in the shim log, and `read_watched=17` on the adapter — the
exact inverse of T4's zero on a _forwarded_ file. The pair is what pins that the
two routes are distinguishable at all.

Two knobs were needed to reach the rung on a Dev Drive host, where the clone
rung otherwise always succeeds: `AGENTHARBORFS_DISABLE_REFLINK=1` and
`AGENTHARBORFS_INTERPOSE_MAX_COPY_BYTES=<bytes>`. The second arrived with a DRY
fix: four copies of the same `InterposeConfig` literal in
`agentharborfs-daemon` (which agreed by luck) became one
`InterposeConfig::for_interpose_session()`, which is also where both knobs are
read and announced.

---

#### A `PROVED` § 5.8 coverage hole, found by the fail-closed gate refusing

The session's most consequential incidental finding, and the gate found it by
saying no.

`PROVED`. A grandchild spawned through MSYS2 bash **does not have the § 5.8
per-process device map**. From the shim's own gate log, one T8 run, two
processes:

```
pid=20508 (bash)   D: → \Device\Volume{b803c5f8-…}\branches\ac01f66500000000   gate:device-map-live
pid=1164  (od.exe) D: → \Device\HarddiskVolume7                                gate:device-map-mismatch
```

`\Device\HarddiskVolume7` is the **host** volume. Mechanism: § 5.8's
process-tree coverage relies on each process binding the map to itself from the
shim's DLL entry point, using the directory named by
`AGENTHARBORFS_DEVICE_MAP_DIRECTORY` — but that variable is **absent from
`agentharborfs-interpose-shim/src/windows/process_hooks.rs`'s
`PROPAGATED_ENV_VARS`**, and that list exists precisely because "MSYS2 /
Cygwin processes construct their own environment blocks when spawning children
and may strip Win32 vars that aren't on their allowlist". MSYS2 strips it and
the self-bind has no directory to bind.

Consequence: for any MSYS2-spawned grandchild — which is every `gcc`, `ld`,
`sh`, `sed` in the bench-nim workload — the § 5.8 safety net is **not in
effect**. The shim's hooks still mediate those processes; the defence-in-depth
does not exist. This is a sharper, **fixable** version of the residual limit
§ 5.8 already states ("safety-net coverage equals shim-_injection_ coverage"):
the cause is a missing allow-list entry, not a Windows limitation.

> **Fixed 2026-09-23** — measured first (700 of 6 034 shim instances of a
> Nim bootstrap outside the net), then closed with regression tests; see that
> entry, "Result 4".

**Not fixed here, deliberately.** Adding `ENV_DEVICE_MAP_DIRECTORY` to that
list is a one-line change that _increases_ the security posture, but it also
(a) puts every grandchild's out-of-workspace traffic on that drive through the
adapter, so it has a real and unmeasured cost on exactly the workload this
campaign benchmarks, and (b) changes path resolution across the whole bench
matrix. It deserves its own decision, its own measurement and its own review —
not a ride-along in a change about something else.

What _was_ done: the two KBP-permission variables were added to
`PROPAGATED_ENV_VARS`, which is safe precisely because the permission is not
trusted on its own — a grandchild without the map still fails the
`QueryDosDeviceW` check and refuses. And T8's workload was rewritten to stay
inside the one process that _does_ have the map (`exec 3< file` applies the
redirection to the current shell; `read` is a builtin; command substitution
would fork a subshell and reintroduce the problem), because a test written over
an `od`/`wc` pipeline would be asserting against this unfixed defect instead of
against T8.

`INFERRED`, and cheap to check: `AGENTHARBORFS_INTERPOSE_OVERLAY` and
`AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL` are also absent from that list,
while `AGENTHARBORFS_INTERPOSE_BLACKLIST` and `…_CARVEOUT` were explicitly
added to it for exactly this reason. If MSYS2 strips them too, the M2
overlay-cache classification is lost in grandchildren the same way the
blacklist was before it was fixed.

---

#### Regression coverage, with ablation results in both directions

Every fix ships with a test, and every test was re-run with its fix disabled
(rebuilt each time).

| test                                                                     | with fix | fix disabled (ablation)                                           |
| ------------------------------------------------------------------------ | -------- | ----------------------------------------------------------------- |
| `windows_mode_dispatch_tests::interpose_without_the_safety_net_…`        | pass     | **fail** — `exec_path` came back as `C:\…\branches\abec69da…`     |
| `windows_mode_dispatch_tests::fskit_mode_is_rejected_on_windows`         | pass     | **fail** — FSKit silently satisfied by the WinFsp transport       |
| `windows_mode_dispatch_tests::safety_net_recognises_every_off_spelling…` | pass     | pure predicate; no ablation applies                               |
| `e2e_…_safety_net_off_bypasses_the_adapter_entirely`                     | pass     | **fail** — 33 145 vs 0 adapter operations _is_ the assertion      |
| `e2e_…_no_safety_net_still_isolates` (pre-existing)                      | pass     | **failed for real** mid-session — see the regression note above   |
| `fd_open_clones_an_over_threshold_file_and_the_clone_shares_blocks`      | pass     | **fail** — declined `Unsupported`, then copied 67 MB              |
| `fd_open_declines_over_threshold_when_the_backstore_cannot_clone`        | pass     | **fail** — `Unsupported`, not `ForwardingUnavailable`             |
| `fd_open_byte_copies_under_threshold_when_the_backstore_cannot_clone`    | pass     | **fail** — copy-up counters not recorded                          |
| `fd_open_declines_under_threshold_when_require_reflink_is_set`           | pass     | **fail** — `require_reflink` ignored on Windows                   |
| `backstore_placement_clone_capability_matches_reality`                   | pass     | **fail** — base on the user-profile volume, `clone_capable=false` |
| `reflink::tests::windows_block_clone_consumes_no_additional_allocation`  | pass     | **fail** — 67 141 632 bytes consumed for a 67 108 864-byte file   |
| `e2e_…_t8_declined_forwarding_falls_back_to_the_mount`                   | pass     | **fail** — workload exited 1; `KbpFallback=0`, `read_watched=0`   |

Ablations applied: the ladder reverted to the bare size gate; placement forced
to the user-profile base; `FSCTL_SET_SPARSE` replaced with an invalid control
code; the Windows mode dispatch replaced with the unconditional WinFsp call;
and `kbp_fallback::is_forwarding_declined` forced to `false`.

One ablation failure is itself informative rather than merely red: the
mode-dispatch ablation reached the developer's **real shared mount** and created
two branches (`…\AgentHarbor\agentharborfs\branches\abec69cb00000023`, `…24`)
that were not cleaned up because the test panicked first. They were left in
place — the mount is owned by another project's live host and seven similarly
orphaned branches from earlier sessions were already there, so reaping them is
its own cleanup task, not something to do underneath a running foreign host.

#### T4 still passes

`PROVED`, unchanged assertion, unchanged tolerance (there is none — it is exact
zero):

```
read_watched=0  write_watched=0  open_watched=0
req=FdOpen for `t4-zero-overhead-<n>.bin` = 4      (forwarding really ran)
open=342                                           (the adapter was live)
```

#### Regression check on the whole Windows sandbox suite

`PROVED`. `just test-rust-package-focused ah-cli --test sandbox_workspace_agentharborfs_windows`
(the § 5.7 canonical isolation detector lives in this binary, so it is the
right gate for anything touching the provider, the launcher or the shim):

```
Summary [ 893.377s] 38 tests run: 37 passed, 1 timed out, 0 skipped
TIMEOUT [ 720.034s] e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises
```

38 tests where the 2026-09-16 baseline had 36 — the two additions are
`e2e_windows_sandbox_interpose_safety_net_off_bypasses_the_adapter_entirely`
and `e2e_windows_sandbox_interpose_t8_declined_forwarding_falls_back_to_the_mount`.

The single timeout is **the same test, at the same budget, as the 2026-09-16
baseline run**, where it passed alone in 512.7 s. **The budget was not raised**,
and the cause was chased rather than assumed:

1. **It is not the backstore-placement change.** Run alone, back to back, one
   variable: default placement (workspace volume) **720.063 s TIMEOUT**;
   `AH_AGENTHARBORFS_BACKSTORE_BASE` pointed at the pre-fix `%TEMP%` location on
   `C:` **720.061 s TIMEOUT**. A matched pair, 2 ms apart. `PROVED` that
   placement is not the cause.
2. **`PROVED` environmental cause.** For the whole of this session the
   **shared per-user mount was owned by another project's host**:

   ```
   pid 34184, started 20:32:39
   "C:/ah-build/active-proxy-20260916\debug\agentharborfs-winfsp-host.exe"
     "C:\Users\zahary\AppData\Local\AgentHarbor\agentharborfs"
     "--workspace-root" "\\?\D:\ah\repro-support\active-proxy-campaign-20260916"
   ```

   Every test that calls `resolve_agentharborfs_control_path()` joins **that**
   mount, whose overlay lower root is a **different project's tree** — so
   in-branch reads of this test's own workspace miss. That is the condition
   `WinFspHost::start_at_default_for_workspace`'s doc comment describes
   ("without it ... every in-branch read miss[es]"), and this test is the only
   one heavy enough (network `git fetch` plus a full MinGW build) for the
   penalty to exceed its budget. Corroboration from the same runs: the two tests
   added by this entry pass reliably in ~1-7 s precisely because they start
   **dedicated** hosts with the correct `--workspace-root`.

**No timing for this test is reported, because I do not believe one is
obtainable on this host in this state.** The shared mount was deliberately not
disturbed - tearing down another project's live host to get a cleaner number
would be worse than not having the number.

An earlier full-suite run in this session reported `36 passed, 1 failed,
1 timed out` — the failure was the `needs_interpose_plumbing` regression
described above, introduced by this work and caught by the pre-existing leak
test. It is fixed, and the four tests that bear on it
(`no_safety_net_still_isolates`, `safety_net_off_bypasses…`, `t8_declined…`,
`t4_zero_overhead…`) pass together in 7.2 s.

#### New measurement hazards (fold into the list)

8. **`fsutil` cannot prove a block clone on ReFS.** `fsutil file layout` rejects
   the volume; `fsutil file queryExtents` returns `LCN: 0xffff…ffff` for every
   extent. Use volume free space, settle-polled, with a paired copy control in
   the same run.
9. **This repo's own harness puts `TMPDIR`/`TEMP` on the workspace volume**
   (`scripts/rust-test-binary-env.sh` → `D:/ah-temp/<id>/run-<pid>`). A
   `tempfile::tempdir()` backstore therefore inherits whatever the _workspace_
   volume supports — on a ReFS Dev Drive, cloning. An ablation that used a
   tempdir to mean "a backstore that cannot clone" silently tested the
   opposite. Declare such conditions (`reflink::set_capability_for_tests`)
   rather than approximating them geographically.
10. **ReFS accounts large writes lazily.** A free-space reading taken right
    after a big write can still describe the pre-write volume, which made a
    genuine clone look like a copy by absorbing the payload's own delayed
    accounting. Settle-poll (two readings 250 ms apart agreeing within 1 MiB)
    and `sync_all` the fixture first.
11. **The op-counters publisher lags by up to 100 ms**, so a baseline taken
    immediately after the host reports ready can miss the host's own readiness
    probe (8 operations: 1 `open`, 2 `get_file_info`, 2 `get_volume_info`,
    `cleanup`, `close`). Use `read_op_counters_quiesced` for baselines too, not
    only for final reads.
12. **`std::fs::copy` clones on a ReFS Dev Drive** (it is `CopyFileExW`, and
    ReFS accelerated copy block-clones). A fast copy-up is therefore not
    evidence that the reflink rung fired.
13. **The 2026-09-16 entry's hazard 1 is now fixed.** `build-interpose-test-binaries` now runs under
    `{{CARGO_DEBUG_ENV}}` like the other build recipes, so alternating it with
    `test-rust-package-focused` no longer invalidates the whole dependency
    graph each way. That was hazard 1 in the 2026-09-16 entry's own
    sub-list; it is now a fixed recipe rather than a note telling readers to
    work around it.

#### Pre-existing breakage noticed in passing

Not caused by this work, not fixed here, recorded so the next person does not
re-diagnose it: **`prek run clippy` fails on this tree for reasons unrelated to
it.** The hook runs `cargo clippy --locked --workspace --tests --all-targets
--all-features --no-deps -- -D warnings`, and under `--all-features` two
pre-existing dead-code warnings in `crates/ah-cli/src/vm/recipe.rs` become
errors: `PersistentVmGcArtifactRegistry::new` is never used (line 2104 binds
`let registry: Option<PersistentVmGcArtifactRegistry> = None;`), and
`run_vm_gc_with_format_and_stale_after` is never used. That file is untouched by
this work (last changed in `c9d31572b`). Scoped to `ah-cli` with the same flags,
those two are the **only** warnings; everything this entry changed
(`agentharborfs-core`, `agentharborfs-proto`, `agentharborfs-daemon`,
`agentharborfs-interpose-shim`, `ah-fs-snapshots`, `ah-cli`) is clippy-clean.
The 2026-09-16 entry recorded the same situation for two lints in the
`platform/` submodule.

#### Not done, and why

- **No wall-clock benchmark.** Two other projects' `cargo`/`rustc` ran
  throughout, unmatched across configurations, and a foreign
  `agentharborfs-winfsp-host` owned the shared mount. Quoting a 522 s-style
  figure from this session would not be a number I believe. Everything above is
  a count or a same-run ratio.
- **The § 5.8 grandchild device-map hole is diagnosed but not fixed** — two
  reasons above.
- **The device map is still whole-drive in the default posture.** The two
  kernel-level scoping ideas are recorded as proposals; both change the
  **shipping** transport and the second removes adapter mediation, and
  therefore blacklist enforcement, for whole out-of-workspace subtrees.
- **The O4/O5 shim-injected experiment** remains the highest-value open item
  and was not attempted here.

#### Where I may be wrong

- The ≈ 90 % pass-through figure is one workload on one host. The _direction_ is
  robust (it agrees with the 2026-09-16 entry's 76 % on a different workload)
  but the second digit is not meaningful.
- The free-space witness assumes nothing else on `D:` allocated a comparable
  amount inside the measured window. It is settle-polled and the signal is 8×
  the assertion ceiling, but on a volume this busy a pathological burst could in
  principle mask a regression. A future tightening would take the copy control
  in the same test rather than in a sibling.
- `FORWARDING_UNAVAILABLE_ERRNO = 66` (`EREMOTE`) is unique **today**, pinned by
  a test that enumerates `FsError` by hand. That test must be updated when a
  variant is added; it will fail loudly rather than silently, which is the best
  available guarantee without making `FsError` enumerable.

---

### 2026-09-17 (later) — The overhead is measured on real compilation, and it is almost all one mechanism

**Machine state, stated before any number.** Windows 11 Pro 26200. Workspace
and bench repos on `D:` — ReFS, `fsutil devdrv query D:` reports a Dev Drive;
68–89 GB free through the session. `%TEMP%`/`%LOCALAPPDATA%` on `C:` (NTFS).
The MinGW toolchain this workload compiles with lives on **`D:`**
(`D:\blocksense-dev-deps\mingw-gcc\…\gcc.exe`) — i.e. on the **same drive
letter as the workspace**, which turns out to be load-bearing (see
"the drive-letter discriminator" below). MSYS2 `/usr/bin/true` lives on `C:`.

Foreign load was present and **not** matched to any prior session. Sampled per
cell (`Get-CimInstance Win32_Process` before and after each one, plus a 30 s
sampler for the follow-up experiments): **10–20 foreign `cargo`/`rustc`
processes throughout** from `D:\ah-codex-targets`, `M:\m\dev\agent-harbor` and
`C:\ah-build\active-proxy-20260916`, with `Win32_Processor` load 43–97 %. A
foreign `agentharborfs-winfsp-host` owned the shared per-user mount for the
whole session, and from ~21:30 a foreign project began running its **own
`ah agent sandbox --fs-snapshots agentharborfs-fuse` sessions with their own
daemon and host** — contention on the exact mechanism under measurement.

Two consequences, applied consistently:

1. **Every cell in the matrix was run inside one invocation**, so the ratio of
   any cell to the `in-place` baseline is a same-run ratio. Absolute
   wall-clocks are reported only to show the samples; they are ~1.2× (CPU-bound
   cells) to ~2.3× (FS-bound cells) larger than the pre-fix matrix quoted in
   the task brief, and that gap is machine state, not the code.
2. **Cross-run comparison against the older matrix is not used for any
   conclusion**, per hazard 1.

**A dedicated WinFsp mount point was used** —
`AGENTHARBORFS_FUSE_MOUNT_POINT=C:\ah-bench-mnt\agentharborfs-overhead`. Every
WinFsp-touching cell therefore spawned its own host with the correct
`--workspace-root`, instead of joining the foreign host pinned to another
project's tree (the condition the earlier 2026-09-17 entry showed makes
in-branch reads miss and cost a test its whole budget). The foreign host was
**not** disturbed. Verified per cell from the live process list: a fresh
`agentharborfs-winfsp-host` pid appeared for each WinFsp / net-ON cell and
**none at all** for the net-OFF cells.

---

#### Task 1 — the harness now has the net-OFF arm as a first-class cell

`bench/ah_bench.py` had **no knowledge of
`AGENTHARBORFS_INTERPOSE_SAFETY_NET`**, so the one configuration that isolates
`FsCore` on a real compile could only be reached by an operator-side env
export — which applies to every cell at once and leaves the report unable to
say which posture produced which number.

Added `agentharborfs-interpose-no-safety-net` as a **provider variant**,
following the existing suffix convention (`-in-memory` / `-hostfs`) rather
than a parallel mechanism:

- the four functions that had each re-implemented suffix stripping
  (`_provider_platform_support`, `_provider_availability`,
  `_provider_required_fs_key`, `_build_script_matrix`) now share one
  `_decompose_provider()` → `ProviderVariant { base, backstore,
safety_net_off }`. A suffix understood by only some of them produces the
  worst failure available — a cell reported under the variant's name having
  silently run the base configuration — and that has happened before with
  `-in-memory`;
- `BenchConfig.windows_interpose_safety_net: bool | None`, `None` meaning
  "inherit the shipping default". **The net-ON default is untouched**; the
  bench never changes the production posture;
- `apply_agentharborfs_cell_env()` aggregates the per-cell overrides and is
  called from **both** sandbox entry points, so a future override cannot land
  on only one arm. `just bench-nim` runs entirely through `run_custom_script`,
  and that is the arm the backstore override was once missing from;
- the cell is **Windows-only** by construction: the safety net _is_ the § 5.8
  DOS device map and there is no POSIX counterpart, so offering the cell
  elsewhere would advertise a distinction the platform does not have. It is
  absent from the POSIX `bench-nim` axis rather than skipped there;
- **the caveat travels with the number.** `BenchConfig.report_caveat` reaches
  the detailed JSON (`cell["caveat"]`), the summary JSON (appended to the
  wall-clock entry's `extra`) and a visible orange line under the cell name in
  the HTML report — not a tooltip, because a reader who sees the ratio must
  see the warning without hovering. The text says in full words that net-OFF
  is a **measurement configuration, not a shippable posture**, and that a
  syscall escaping the shim's hooks reaches the **host** workspace.

Coverage: `just test-bench-harness` goes **58 → 68 tests**, all passing. Two
ablations, each rebuilt and re-run:

| ablation                                                            | result                                                             |
| ------------------------------------------------------------------- | ------------------------------------------------------------------ |
| drop `apply_windows_interpose_safety_net_env` from the scripted arm | **fail** — `AGENTHARBORFS_INTERPOSE_SAFETY_NET` is `None`, not `0` |
| remove the `NOT A SHIPPABLE POSTURE` sentence from the caveat       | **fail** — `test_matrix_cell_carries_env_override_and_caveat`      |

The `Justfile`'s bench-matrix comment no longer tells readers to export the
variable by hand; it names the cell and says why the hand-export is worse.

---

#### Task 2 — the post-fix matrix, two rounds, every cell a same-run ratio

`PROVED`. `bench/ah_bench.py --projects nim-bootstrap --run-script
bench/scripts/builtin/bench-nim-bootstrap.sh --sandbox both --fs
disable,agentharborfs-winfsp,agentharborfs-interpose,agentharborfs-interpose-no-safety-net
--snapshot-modes none --warmup-level none --no-rebuild`, run twice
back-to-back. Release binaries built fresh this session (`ah.exe`,
`agentharborfs_interpose_shim.dll`, `agentharborfs-daemon.exe`,
`agentharborfs-winfsp-host.exe`, all timestamped within the session) — so
hazard 3 (stale shim) does not apply. All ten cells exited 0.

| cell                                         | round 1          | round 2          | mean ratio |
| -------------------------------------------- | ---------------- | ---------------- | ---------- |
| `in-place` (baseline)                        | 355.3 s = 1.00×  | 334.0 s = 1.00×  | **1.00×**  |
| `sandbox-only` (no FS provider, **no shim**) | 389.2 s = 1.10×  | 364.0 s = 1.09×  | **1.09×**  |
| `interpose`, § 5.8 net **OFF**               | 661.7 s = 1.86×  | 657.0 s = 1.97×  | **1.91×**  |
| `interpose`, § 5.8 net **ON** (default)      | 2121.2 s = 5.97× | 2346.7 s = 7.03× | **6.50×**  |
| `winfsp` (**the shipping transport**)        | 2186.8 s = 6.16× | 2208.1 s = 6.61× | **6.38×**  |

The two rounds agree to well inside the ±25 % spread hazard 1 warns about, and
the ordering is identical. `winfsp` and `interpose net-ON` are **not
distinguishable from each other** (6.38× vs 6.50×, and their round-to-round
spread straddles the gap) — do not read a difference there.

Per phase, mean of the two rounds' ratios to the same round's `in-place`:

| phase          | net OFF | net ON | winfsp |
| -------------- | ------- | ------ | ------ |
| csources-clone | 2.4×    | 3.2×   | 3.4×   |
| csources-build | 1.4×    | 4.1×   | 4.2×   |
| koch-compile   | 3.2×    | 24×    | 23×    |
| koch-boot      | 2.1×    | 7.4×   | 7.0×   |
| koch-tools     | 2.1×    | 8.1×   | 8.0×   |

**One incidental but load-bearing isolation result.** The net-OFF cells left
the workspace **byte-clean** (`workspace_dirty` is `None` for both rounds'
net-OFF, net-ON and winfsp cells), i.e. the shim's hook coverage held across
an entire real Nim bootstrap — csources fetch, ~1000 gcc/as/ld spawns, two
compiler self-hosting rounds and the tools build — **with no § 5.8 safety net
behind it**. That is much stronger standing evidence for
`Local-Sandboxing-on-Windows.md:303` than the leak-test workload
`e2e_windows_sandbox_interpose_no_safety_net_still_isolates` uses. (Only
`sandbox-only` dirtied the tree, which is what `--fs-snapshots disable` means.)

---

#### Task 3 — the attribution, and it is not where the brief expected

##### The ladder, measured in one contention-matched session

`PROVED`. All five postures back-to-back in one session, two passes (counters
off / on), 50 iterations per measurement. Contention sampled before and after
every arm: 16–20 foreign busy processes, CPU 59–90 %.

| arm                          | `gcc --version` spawn | `/usr/bin/true` spawn | `test -f` **in**-workspace | `test -f` **out-of**-workspace |
| ---------------------------- | --------------------- | --------------------- | -------------------------- | ------------------------------ |
| native (no sandbox)          | 53.7 / 30.6 ms        | 35.5 / 27.8 ms        | 1.36 / 0.97 ms             | 1.35 / 0.94 ms                 |
| `sandbox-only` (**no shim**) | 68.8 / 50.3 ms        | 89.6 / 41.3 ms        | 1.74 / 0.95 ms             | 1.90 / 1.38 ms                 |
| interpose, net **OFF**       | 64.7 / 63.8 ms        | 89.9 / 70.2 ms        | 3.62 / 3.10 ms             | 3.06 / 2.59 ms                 |
| interpose, net **ON**        | 454.2 / 406.1 ms      | 75.7 / 76.2 ms        | 6.27 / 6.05 ms             | 49.9 / 47.3 ms                 |
| `winfsp` (shipping)          | 516.7 / 614.9 ms      | 113.3 / 95.6 ms       | 5.61 / 3.76 ms             | 45.2 / 34.5 ms                 |

Two samples per cell, the second taken with the op counters enabled (which add
a clock read and an atomic per callback, so the two passes are **not**
comparable to each other — only within a pass).

**This completes the 2×2 the 2026-09-16 entry said had never been measured.**
The missing square — in-workspace metadata with the map off, i.e. `FsCore` +
FD forwarding with no transport anywhere — is **3.1–3.6 ms**, against
1.0–1.4 ms native. `FsCore`'s own per-metadata-operation cost on a real
workload is therefore **≈ 2–2.5× native, not 46×.**

|                                  | map OFF (clean instrument) | map ON / WinFsp    |
| -------------------------------- | -------------------------- | ------------------ |
| **out-of-workspace** metadata op | **3.06 / 2.59 ms**         | **49.9 / 47.3 ms** |
| **in-workspace** metadata op     | **3.62 / 3.10 ms**         | **6.27 / 6.05 ms** |

##### The drive-letter discriminator — the mechanism, isolated on purpose

`PROVED`, and it is the sharpest result of the session. In the **same** net-ON
arm:

- `gcc.exe`, which lives on **`D:`** — the workspace's drive letter, the one
  § 5.8 redirects — costs **454 ms** to spawn, against 65 ms with the map off.
- `/usr/bin/true`, which lives on **`C:`**, costs **76 ms**, against 90 ms
  with the map off — i.e. **unaffected, if anything faster.**

The two children are equally shimmed, equally sandboxed, equally spawned from
the same MSYS2 `bash` in the same session seconds apart. The only difference
is which drive letter their image and DLLs resolve through. So the device map
does not tax "process spawn"; **it taxes the image load and page-in of
children whose binaries happen to sit on the redirected letter**, which is
exactly the traffic O3 identified as invisible to every path hook.

> **Mechanism corrected 2026-09-23.** The discriminator is right; the mechanism
> is not. A `D:`-resident `gcc` names dozens of `D:` toolchain paths (its specs,
> `-B` prefixes, include and library directories), and the classifier walks the
> ancestors of each through the map; `/usr/bin/true` names almost none. Image
> load and page-in are 1.8–4.2 % of adapter operations (escape census,
> 2026-09-23 entry).

`INFERRED`, and important for any product claim: **a large part of this host's
measured penalty is a layout artifact.** The toolchain being on the same drive
letter as the workspace is a property of this machine, not of AgentHarborFS.
On a host with the workspace on `D:` and the toolchain on `C:`, the same
build's per-spawn cost would look like the `/usr/bin/true` row.

##### The op counters on a real process tree: the target really is count, not speed

`PROVED`, `AGENTHARBORFS_WINFSP_OP_COUNTERS`, whole-arm totals:

| posture           | adapter operations | adapter time | **mean per callback** | pass-through share of split-capable callbacks (time / count) |
| ----------------- | ------------------ | ------------ | --------------------- | ------------------------------------------------------------ |
| interpose net ON  | **433 756**        | 15 183 ms    | **35.0 µs**           | 62.6 % / 56.8 %                                              |
| winfsp (shipping) | **433 805**        | 17 889 ms    | **41.2 µs**           | 64.6 % / 56.8 %                                              |

Three findings fall out, and the first should change how the two arms are
talked about:

1. **In the default posture the two transports issue the SAME adapter
   operations — 433 756 vs 433 805, a 0.011 % difference**, with identical
   pass-through composition and per-callback counts matching to ~0.1 % across
   every callback (`get_security_by_name` 72 478 / 72 480, `open` 63 567 /
   63 568, `get_file_info` 120 188 / 120 131, `read_directory` 46 691 /
   46 692). With the § 5.8 map installed, "interpose" and "WinFsp" are not two
   transports doing different amounts of work; they are the same adapter load.
   That is why their wall-clock ratios (6.50× / 6.38×) are indistinguishable.
2. **41 µs is confirmed, on a process tree, and `FsCore`'s global `nodes`
   mutex does not blow up under it.** The 2026-09-16 entry's per-callback mean
   came from a single-process T4 session and was flagged as unable to show lock
   contention. Re-measured across 50 process spawns plus 200 metadata
   operations it is 35.0 µs (interpose) / 41.2 µs (winfsp) — the **same**
   order, not worse. H2's queueing-delay branch is **not supported** by this
   measurement; the call-volume branch is.
3. **`read_overlay = 0` in both postures.** Every byte the adapter read was
   pass-through — out-of-workspace objects (gcc's own image and spec files on
   `D:`). No workspace file data was served by the adapter in either posture,
   which is T4's property holding outside T4's test.

##### The ~440-operations-per-`test -f` estimate: now measured, and it was right

`PROVED` by difference-of-deltas. The probe marks the counters snapshot around
each stage; each mark sequence itself costs adapter operations (it polls the
snapshot file for quiescence), so a raw stage delta is swamped by the
instrument — **this is the campaign's own hazard reappearing inside my own
probe, and it is why the numbers below are differences between two intervals
that each contain one identical mark sequence** (the two stat control
intervals differ by 3.5 %, which bounds the residual).

| operation                       | interpose net ON | winfsp    |
| ------------------------------- | ---------------- | --------- |
| `test -f`, **out-of-workspace** | **~488 ops**     | ~487 ops  |
| `test -f`, **in-workspace**     | ~65 ops          | ~55 ops   |
| `gcc --version` spawn           | **~2517 ops**    | ~2516 ops |
| `/usr/bin/true` spawn           | ~143 ops         | ~143 ops  |

The 2026-09-16 entry inferred "**on the order of ~440 adapter operations per
`test -f`**" by dividing one workload's timing by another's per-call latency,
and flagged the number as unsafe. **Measured directly it is ~488.** The
conclusion it was used to support — _the target is operation count, not adapter
speed_ — is confirmed, and now rests on a direct count.

The count model also closes on itself. At the measured end-to-end cost of
≈ 97 µs per adapter operation (35–41 µs inside the adapter plus the driver
round trip and context switches):

- in-workspace `test -f`: 65 × 97 µs = 6.3 ms — **measured 6.05 ms**;
- out-of-workspace `test -f`: 488 × 97 µs = 47.3 ms — **measured 47.27 ms**.

Two cells, one constant, no free parameters. And `/usr/bin/true` needing
**17× fewer** adapter operations than `gcc` is the same drive-letter
discriminator seen in the counter domain rather than the time domain.

##### Per-process cost: the brief's hypothesis, tested and largely refuted

The task brief proposed that per-process cost is the dominant term for
compilation and that it is not `FsCore` — citing 20 ms native → 67 ms net-OFF
→ 305 ms net-ON, and ~47 ms × ~1000 spawns as "most of a build". Measured:

- **The 47 ms is mostly the sandbox, not the shim.** `sandbox-only` — which
  injects **no shim at all** (`ah-cli`'s `agentharborfs_windows_mode` gates
  injection on the provider being an AgentHarborFS transport) — already costs
  50.3 / 68.8 ms per `gcc` spawn against 30.6 / 53.7 ms native. The shim's
  injection, DLL init and daemon handshake add the remainder: in the
  counters-off pass net-OFF (64.7 ms) is **below** `sandbox-only` (68.8 ms),
  i.e. indistinguishable; in the counters-on pass it adds ~13 ms. So the
  per-process term splits roughly **native 48 % / sandbox 31 % / shim 21 %**,
  and the shim's share is the smallest of the three.
- **Against the whole-build arithmetic it is not the dominant term either.**
  Net-OFF's total penalty on the real build is 0.91× of baseline
  (1.91× − 1.00×) ≈ **300 s** on a ~345 s baseline. The shim's per-spawn
  contribution, at ~13 ms × ~3000 processes (≈1000 `gcc` invocations, each of
  which also spawns `cc1` and `as`), is ≈ 40 s — about **13 %** of net-OFF's
  penalty. The rest is per-metadata-operation cost.
- **In the shipping posture per-process cost IS the dominant term, but its
  cause is the device map, not the shim or `FsCore`.** +342 ms per `gcc` spawn
  (454 − 65 with the map on vs off) × ~3000 processes ≈ **1000 s**, against a
  total net-ON penalty of ~1900 s. And its mechanism is now named and
  measured: ~2517 adapter operations per spawn, of which the drive-letter
  discriminator shows the overwhelming majority is image/DLL resolution
  through the redirected letter. _(Corrected 2026-09-23: the majority is the
  shim's classifier walking the toolchain paths the child names; image/DLL
  traffic is 1.8–4.2 % — see that entry.)_

So the redirection the brief anticipated does happen — **away from
`FsCore`** — but not toward the shim. It lands on the § 5.8 whole-drive
redirect, which is also where the metadata cost lands. One mechanism, both
symptoms.

##### The attribution, in one table

`PROVED` (matrix means of two same-run ratios):

| term                                                               | share of baseline | share of the shipping posture's penalty |
| ------------------------------------------------------------------ | ----------------- | --------------------------------------- |
| sandbox itself (AppContainer/job/env, **no shim**)                 | +0.09×            | **1.7 %**                               |
| shim + daemon + `FsCore` + FD forwarding (no transport)            | +0.82×            | **15.2 %**                              |
| **§ 5.8 whole-drive device map → adapter for everything unhooked** | **+4.59×**        | **85 %** (net-ON) / 83 % (winfsp)       |

The sandbox is close to free. `FsCore` is cheap. **Roughly five sixths of
AgentHarborFS's cost on real compilation, in the posture that ships, is the
whole-drive redirect putting traffic the sandbox had already decided not to
mediate through a user-mode filesystem** — 57 % of the adapter's operations
and 65 % of its time are `BranchPassthrough`, and `read_overlay` is zero.

> **Refined 2026-09-23.** The table's third row says "for everything unhooked";
> in interpose mode that traffic is ~95 % the shim's own classifier walk
> (`GetLongPathNameW` over path ancestors, through the map). The attribution to
> the redirect stands; what it redirects is mostly the shim's own I/O. The
> same shim is injected into WinFsp-transport sessions, which is why the two
> arms issued identical adapter loads (433 756 vs 433 805 above): gating the
> walk removes 89.8 % of a `gcc` compile's adapter operations on the shipping
> WinFsp transport too. See the 2026-09-23 entry, Result 5.

##### Can real compilation get on par with native? By operation class

Direct answer: **not in the default posture without changing the redirect, and
plausibly yes for everything else.**

| operation class            | status                                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **bulk data I/O**          | **already at parity, structurally.** T4 proves the adapter sees zero read/write callbacks for a forwarded file, and this session's counters show `read_overlay = 0` in both shipping-posture arms — every adapter read was out-of-workspace pass-through. The kernel serves workspace file data on a real NTFS/ReFS handle. Nothing to recover here.                                                                     |
| **per-open**               | **reachable.** In-workspace opens cost ~65 adapter operations end-to-end with the transport and ~2–2.5× native with FD forwarding alone. Reducing the count is ordinary engineering (`FileInfoTimeout`, fewer resolution round trips), not architecture.                                                                                                                                                                 |
| **per-metadata-operation** | **reachable for in-workspace traffic** (3.1 ms vs 1.0 ms native with forwarding; 6.1 ms with the transport). **Structurally hard for out-of-workspace traffic on the redirected letter** — 47 ms, ~488 operations, and R3 already refuted the user-space respelling answer because O3's traffic never enters the shim. _(2026-09-23: it does enter the shim — most of it is the shim's own classifier; see that entry.)_ |
| **per-process**            | **reachable to ~1.5–2× native, not to parity.** The floor is the sandbox (+31 % of the per-spawn cost with no shim at all); the shim adds ~21 %. The +342 ms the device map adds per `D:`-resident child is not a per-process cost at all — it is per-image-load metadata cost, and it disappears for `C:`-resident children in the same session.                                                                        |

**What specifically would have to change**, in value order:

1. **Scope the redirect to a subtree.** This is 85 % of the bill and every
   other lever is second-order against it. A DOS device map redirects a whole
   drive _letter_, never a subtree, so this needs a kernel-level primitive —
   the two ideas recorded in the earlier 2026-09-17 entry (an object
   _directory_ at `\??\D:` with per-top-level-name symlinks; or reparse points
   emitted by the adapter). Both change the **shipping** transport and the
   second removes adapter mediation, and therefore blacklist enforcement, for
   whole out-of-workspace subtrees. Neither is attempted here. **The redirect
   must not simply be reverted — it closed a real sandbox escape.**
2. **`FileInfoTimeout`.** The target is operation _count_ and this setting's
   only job is to stop the kernel re-asking. O5 proved the stated
   justification for pinning it to `0` is mechanically impossible, and the
   earlier no-shim experiment found the documented failure does not reproduce
   (0/20 against a claimed 70 % rate). The knobs to run the last arm exist
   (`AGENTHARBORFS_WINFSP_FILE_INFO_TIMEOUT_MS`,
   `AGENTHARBORFS_WINFSP_FLUSH_AND_PURGE_ON_CLEANUP`). Still the best value
   per hour on the list.
3. **Nothing on `FsCore`.** It is +0.82× of baseline and ~2–2.5× on metadata.
   Optimising it cannot move a 6.4× number.
4. **Nothing on adapter speed.** 41 µs is an ordinary WinFsp round trip,
   re-confirmed on a process tree.

---

#### The ReFS block-cloning fix: what I can and cannot say

**I do not have a trustworthy wall-clock figure for it, and I am not going to
quote one.** Recording exactly why, because the attempt produced two real
findings.

The only sound way to price it is an **ablation inside one session** —
cross-run comparison against the pre-fix matrix is precisely what hazard 1
forbids, and this host's foreign load was not matched to that run. The
ablation was set up as `AGENTHARBORFS_DISABLE_REFLINK=1` vs default on the
net-OFF cell, and it needed one non-obvious correction:

- `PROVED` **confound, found before running**: `AGENTHARBORFS_DISABLE_REFLINK`
  is consulted by `reflink::volume_supports_block_clone`, which is also what
  `config::backstore_placement_for_workspace` uses to decide **where** the
  backstore goes. Disabling the clone rung therefore _also_ relocates the
  backstore from the workspace volume (`D:`, ReFS) to the user-profile volume
  (`C:`, NTFS) — varying filesystem, volume and clone rung at once. Pinning
  `AH_AGENTHARBORFS_BACKSTORE_BASE` in both arms (placement rule 1: the env
  override always wins, while `clone_capable` still reports the truth) removes
  it. Anyone repeating this must do the same.

The run then hit two things that make its numbers unusable:

1. `PROVED` **a hang, not previously seen.** With
   `AH_AGENTHARBORFS_BACKSTORE_BASE` pointed at `D:\ah-bench-backstore`, the
   net-OFF cell stopped making progress at 21:01:12 in the `koch-tools`
   nimble-vendor pre-seed step. The deepest `bash` (the script's subshell) sat
   for **33 minutes with no child process**, and the last backstore write was
   `dist\nimble\vendor\stew\.git\…` timestamped at exactly the second that
   subshell was created. A blocked `bash` with no children is blocked in a
   syscall — the shape of a stall in the hooked path or the daemon pipe. The
   **same cell completed normally twice** in the matrix rounds with the default
   backstore base, so this is either specific to the override or to the
   concurrent foreign AgentHarborFS session. **Not diagnosed; recorded as its
   own item.** (A `Get-CimInstance Win32_Thread` query against the hung process
   itself hung, which is worth knowing before reaching for it.)
2. `PROVED` **foreign contention on the mechanism under test.** From ~21:30 a
   foreign project was running its own `ah agent sandbox` + daemon + WinFsp
   host. Even had the arms completed, a pair straddling that is not a matched
   pair.

What can be said, labelled honestly:

- `PROVED` that the fix is **in this tree and is the code under test**:
  commits `73bc31edc` ("make Windows block cloning actually clone, and place
  the backstore where it can") and `10d961280`, with `FSCTL_SET_SPARSE` around
  the destination sizing in `agentharborfs-core/src/reflink.rs`. Its own
  regression tests assert the volume free-space property directly, which is
  the witness that catches the original defect.
- `INFERRED`, and this is the part a future measurement should attack first:
  **a from-scratch compile is close to the worst case for showing the fix
  off.** Block cloning accelerates _copy-up of files that already exist in the
  lower layer_; the Nim bootstrap overwhelmingly **creates** new files
  (csources output, `nimcache`, `bin/*`, vendored `dist/*` checkouts). The
  net-OFF session's backstore held **2194 MB across 14 033 files**, and the
  newest entries were freshly fetched vendor trees, not copied-up workspace
  files. Against that, hazard 12 says `std::fs::copy` is `CopyFileExW`, which
  on a ReFS Dev Drive block-clones _by itself_ — so on this host even the
  bounded byte-copy rung is already O(metadata). Both effects push the same
  way: the fix's value on `bench-nim`, on a Dev Drive, is expected to be
  small, and its real value is on workloads that modify large existing files
  and on hosts whose backstore volume cannot clone.
- The honest headline is therefore **not** "the ReFS fix moved real
  compilation". It is: **the ReFS fix removed a 100× copy-up regression from
  the copy-up path and is correct, but copy-up is not what this workload does,
  and it is not where the 6.4× lives.** The 6.4× is the § 5.8 redirect, and
  that is now measured rather than argued.

**The narrowest experiment that finishes this**, for whoever picks it up:
`AGENTHARBORFS_DISABLE_REFLINK=1` vs default, `AH_AGENTHARBORFS_BACKSTORE_BASE`
pinned in both arms, interleaved A-B-A-B, on a host with **no** other
AgentHarborFS session running — and report the **backstore's byte
consumption** as the primary signal (contention-immune) with wall clock as
secondary. A workload that edits existing large files would show it far better
than `bench-nim`.

---

#### Not done, and why

- **`bench-llvm-subset` was not run.** It has never been run and would be a
  valuable second, independent real-compilation workload (C++, different
  spawn-to-I/O ratio). The two matrix rounds plus the follow-ups consumed the
  session; one workload is thin evidence for a product claim and this remains
  the top open item on the measurement side. `bench-chromium` was not run and
  was not considered.
- **T4 was not re-run.** This entry's diff is **`bench/` plus one `Justfile`
  comment — zero Rust** (verified: `git diff --stat` touches only
  `bench/ah_bench.py`, `bench/test_ah_bench.py`, `bench/report/index.html`,
  `Justfile`), so nothing in T4's build graph or behaviour changed. Running it
  would have required a debug build of the `ah-cli` test binaries, which
  hazard-list experience puts at 60–90 GB — not available alongside a bench
  matrix on a volume that started the session at 89 GB. Stated as a trade-off,
  not as a claim that T4 was verified.
- **The O4/O5 shim-injected experiment** remains the highest-value open item
  and was not attempted, again.
- **No default was changed.** Net-ON remains the shipping posture.

#### New measurement hazards (fold into the list)

14. **A probe that reads the op-counters snapshot from inside the sandbox
    swamps its own stage deltas.** Each quiescence poll is a process spawn plus
    file reads _through the adapter_ — here ~37 000 adapter operations per mark
    sequence, against ~3 300 for the 50 operations being measured. Attribute by
    **difference of two intervals that each contain one identical mark
    sequence**, and report the two controls so the residual is visible.
15. **The op counters are not free.** They add a clock read and an atomic per
    callback. Run timing arms and counting arms separately and never compare a
    counters-on wall-clock to a counters-off one.
16. **`AGENTHARBORFS_DISABLE_REFLINK` silently moves the backstore.** It is
    consulted by the same predicate `backstore_placement_for_workspace` uses,
    so using it as a clone-rung ablation also changes volume and filesystem.
    Pin `AH_AGENTHARBORFS_BACKSTORE_BASE` in both arms.
17. **A foreign `ah agent sandbox` session is worse than foreign `cargo`.**
    Another project on this host runs its own AgentHarborFS sandboxes with
    their own daemon and WinFsp host. That is contention on the mechanism under
    measurement, not just on the CPU. Sample for it explicitly (match on the
    command line's target-directory prefix, not the image name) before and
    during any arm.
18. **Use `AGENTHARBORFS_FUSE_MOUNT_POINT` to get a dedicated host** instead
    of tearing down a foreign one. `ensure_process_winfsp_host` joins whatever
    owns the per-user mount; overriding the mount point gives a private host
    with the correct `--workspace-root` and leaves the other project alone.
    Verify it worked by watching for a fresh host pid per cell.
19. **`Get-CimInstance Win32_Thread` against a process hung in the hooked path
    hangs too.** Do not reach for it as a first diagnostic.

#### Where I may be wrong

- The absolute wall-clocks are inflated by unmatched foreign load, and the
  inflation is **not uniform**: the FS-bound cells ran at 22–30 % CPU while
  the CPU-bound baseline ran at 62–85 %, so contention plausibly stretches the
  baseline _more_ in relative terms and the true ratios may be **larger** than
  6.4×, not smaller. The direction of the bias is argued, not measured.
- The ≈ 97 µs end-to-end per-operation constant is fitted to two points from
  one arm. It closes on both to within 5 %, which is why it is stated, but two
  points do not establish linearity.
- The per-process split (native 48 % / sandbox 31 % / shim 21 %) comes from
  differences between arms whose individual spreads overlap; the _ordering_
  (sandbox ≥ shim) is robust across both passes, the percentages are not.
- The drive-letter discriminator is one pair of binaries on one host. The
  mechanism is well-supported by the counter data (143 vs 2517 operations per
  spawn), but "move the toolchain to another letter and the cost goes away" is
  a prediction I did not test.
- The claim that the two transports issue identical adapter load holds for
  _this_ workload in the default posture. A workload dominated by in-workspace
  writes should diverge, because interpose writes through a forwarded handle
  and WinFsp writes through the adapter.

---

### 2026-09-23 — The escape census: the § 5.8 net mostly absorbs the shim's own classifier

**Goal.** Answer the question the aggregate counters could not: in
`agentharborfs-interpose` mode with the § 5.8 net ON, **why** does each adapter
operation reach the adapter? The design premise (`Local-Sandboxing-on-Windows.md`
§ 5.8, first paragraph) is that the shim's hook coverage is the isolation
mechanism and the device map is a fail-closed safety net. The map points at a
working overlay, so traffic that bypasses every hook silently succeeds and a
coverage gap is invisible. The census splits adapter traffic into (a) objects a
hook classified and handed back to the real API, (b) traffic that never entered
a hook — the true escapes — categorized by cause, and, as it turned out,
(c) traffic the shim generates itself. The answer decides between the pending
map-target redesign (point the map at an unreachable target, respell at
`CreateProcess`) and materially extending hook coverage.

**Machine state.** Windows 11 Pro 26200, workspace and MinGW toolchain on `D:`
(ReFS Dev Drive, 170–201 GB free), scratch/logs/census files on `C:`. No foreign
`cargo`/`rustc` in this worktree's target dir during any measured run (a foreign
`D:\ah\installer` build ran early in the session); `Win32_Processor` load 6 % at
the start of the first bench run. Release binaries (`ah.exe`,
`agentharborfs_interpose_shim.dll`, `agentharborfs-daemon.exe`,
`agentharborfs-winfsp-host.exe`) were rebuilt from this tree before every run
that used them (mtimes checked; hazard 3). **No wall-clock figure below is
compared across runs**: every census run has the census, the op counters and
per-hook shim logging on (hazards 15 and 20+). Every number is an operation or
process **count**.

#### The instrument

- **Host side** — `AGENTHARBORFS_WINFSP_OP_CENSUS=<file>`
  (`crates/agentharborfs-winfsp-host/src/op_counters.rs`, `census`): one row per
  (originating pid, virtual path) with per-callback counts and the
  pass-through/overlay split; the originating pid comes from
  `FspFileSystemOperationProcessIdF` (valid for Create-kind requests; `0` for
  handle-scoped callbacks). The host also records, **on first sight**, each
  originating process's parent pid and image (`OpenProcess` +
  `QueryFullProcessImageNameW` + `NtQueryInformationProcess`), because an
  unshimmed process leaves no other trace. Zero-cost when the variable is
  unset (one relaxed bool load; the path's UTF-8 conversion happens behind the
  gate). The publisher is off the redirected drive by construction and its
  interval stretches to keep it under 20 % of one thread.
- **Shim side** — the per-process hook logs (`AGENTHARBORFS_INTERPOSE_LOG_DIR`)
  plus two lines this entry added: `device-map status pid=… status=…` (the bind
  outcome was never visible: the success line was emitted from inside the bind,
  which runs before `log::init`, so it was silently dropped), and
  `hook=shim:GetLongPathNameW` for the classifier's own `GetLongPathNameW` call
  (see below).
- **The join** — `bench/escape_census.py` (unit-tested by
  `bench/test_escape_census.py`, run by `just test-bench-harness`). Joins at
  (pid, path) granularity, attributes the kernel's image open inside
  `NtCreateUserProcess` to the **creator** (that is where WinFsp attributes it),
  and assigns every operation to exactly one cause; the per-cause totals are
  asserted to sum to the census total.
- **Inventory, not sample.** Every run below: `census_dropped_ops = 0`, and for
  every censused callback the per-path rows sum to the aggregate counter of the
  same name (the observer-effect check) — exactly for the probes; within 1–3
  operations per callback for the Nim run, whose host `ah` terminates with
  `TerminateProcess` before the final snapshot (new hazard 22).
- **Regression test** —
  `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified`
  (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`): a real
  MinGW compile + link + run + an MSYS2 program from a forked shell, against a
  dedicated host; asserts the inventory identity, that every shimmed process
  bound the device map, and that **no** adapter operation from the sandbox tree
  is unclassified (every one is hook-classified, the shim's own I/O, an image
  load, or a process-startup directory open).

#### Result 1 — a `gcc` compile: 54 % of adapter traffic is the shim's own I/O (lower bound), 4.5 % escapes

`PROVED`. Command: `census-run.sh gcc2 cmd-gcc.sh` (scratch driver: `ah agent
sandbox --fs-snapshots agentharborfs-interpose -- bash ./cmd.sh` with a fresh
dedicated host; the workload is `gcc -O1 -c probe.c; gcc probe.o -o probe.exe;
./probe.exe`), analyzed with `python3 bench/escape_census.py --census
census.tsv --shim-logs logs --counters counters.txt`. 13 shimmed processes,
33 766 adapter operations (identity exact on all 8 callbacks):

| group                    | cause                                                            |    ops |  share |
| ------------------------ | ---------------------------------------------------------------- | -----: | -----: |
| hook-classified          | `classified` (pid-attributed)                                    |  6 870 | 20.3 % |
|                          | `handle-scoped-named`                                            |  7 048 | 20.9 % |
| **shim's own I/O**       | `shim-internal` (ancestors of what the classifier canonicalized) |  8 039 | 23.8 % |
|                          | `handle-scoped-shim-internal`                                    | 10 228 | 30.3 % |
| **never entered a hook** | `handle-scoped-spawn-image` (page-ins of spawned images)         |    991 |  2.9 % |
|                          | `spawn-image` (kernel image open, creator's context)             |    430 |  1.3 % |
|                          | `loader-image` (the injected shim DLLs themselves)               |     76 |  0.2 % |
|                          | `startup-directory` (a process's cwd handle)                     |     14 | 0.04 % |
| outside the tree         | `MsMpEng.exe` scanning spawned images; control file              |     70 |  0.2 % |

The "escapes" are image loads and startup directories, **and nothing else** —
no unhooked open of an ordinary file or directory anywhere.

#### Result 2 — the shim's classifier walks every ancestor of every path, through the map

`PROVED` by a controlled probe. `walk.exe` (scratch, MinGW-built, image on `C:`)
calls one API in a loop against `D:\…\x86_64-w64-mingw32\include\stdio.h`
(outside the workspace, on the redirected drive), each mode in its own process:

| mode (100 calls)                  | shim hook lines | `shim:GetLongPathNameW` lines | pid-attributed adapter ops |
| --------------------------------- | --------------: | ----------------------------: | -------------------------: |
| nothing (process start/exit only) |              11 |                             5 |                          2 |
| `GetFileAttributesW`              |             411 |                           205 |                      1 802 |
| `GetLongPathNameW`                |           1 911 |                         1 405 |                     12 002 |

plus 18 094 handle-scoped operations between them, **91.1 %** of the probe
session's adapter traffic attributed to the shim's own I/O. The mechanism, in
source: `canonicalize_for_daemon` (`agentharborfs-interpose-shim/src/windows/mod.rs`)
calls `get_long_path_name` on **every** path it classifies, workspace or not, and
that helper calls `GetLongPathNameW` **twice** (a size query, then the fill).
`GetLongPathNameW` probes the full path and opens + enumerates the parent of
every component that could be an 8.3 name. It runs inside a hook, so those
nested opens pass the re-entrancy guard **unlogged** — which is why they looked,
to every previous analysis, like traffic "no path hook sees".

**The ablation, which makes the attribution exact rather than a lower bound.**
A measurement-only shim build (not committed; `ablation-glpn.py` in the session
scratch) that skips `GetLongPathNameW` unless the path contains `~` (every
auto-generated 8.3 name does) and calls it once when it does, same workload,
same session: `census-run.sh gcc-ablation cmd-gcc.sh … AGENTHARBORFS_INTERPOSE_SHIM_PATH=<ablation dll>`:

|                          | adapter ops | `get_file_info` | `get_security_by_name` | `open` | `read_directory` | `read` |
| ------------------------ | ----------: | --------------: | ---------------------: | -----: | ---------------: | -----: |
| shipping shim            |  **33 766** |          12 595 |                  9 103 |  6 314 |            4 306 |  1 443 |
| `GetLongPathNameW` gated |   **3 434** |             844 |                    843 |    316 |            **0** |  1 426 |

**−89.8 % of adapter operations.** Data reads (`read`) are unchanged; every
directory enumeration the adapter served came from the classifier. The walk also
inflated rows the census had credited as hook-classified — `stdio.h` itself:
36 → 6 opens — so the 54 % "shim's own I/O" share above is a lower bound and the
true share, for this workload, is ~90 %. The compile still succeeded; the
ablation's semantics are discussed under the recommendation.

#### Result 3 — the Nim bootstrap

`PROVED`. `python3 bench/ah_bench.py --projects nim-bootstrap --run-script
<wrapper> --sandbox yes --fs agentharborfs-interpose --snapshot-modes none
--warmup-level none --no-rebuild`, with `AGENTHARBORFS_FUSE_MOUNT_POINT` pointing
at a private mount (dedicated host), census + counters + per-process shim logs
on, `APPDATA`/`AH_HOME` isolated to scratch. The wrapper runs
`bench-nim-bootstrap.sh` and then idles 60 s so the host publishes a final
snapshot before `ah` terminates it. Run twice — with the shim as shipped
before this entry's fix ("pre") and with it ("post") — every phase exiting 0
both times. Rows restricted to the bench session's branch with `--branch`
(hazard 23). 6 034 shim instances in both runs; ~6.5 M hook-log lines,
1.6 GB of logs, 285 k (pre) / 366 k (post) census rows, 0 dropped.

| cause                                                                  |    pre-fix ops |      share |   post-fix ops |      share |
| ---------------------------------------------------------------------- | -------------: | ---------: | -------------: | ---------: |
| **total adapter operations**                                           | **31 534 829** |            | **32 108 657** |            |
| `classified`                                                           |      7 219 355 |     22.9 % |      7 318 208 |     22.8 % |
| `handle-scoped-named`                                                  |     14 062 067 |     44.6 % |     14 214 200 |     44.3 % |
| **= hook-classified**                                                  |     21 281 422 | **67.5 %** |     21 532 408 | **67.1 %** |
| `shim-internal`                                                        |      7 727 769 |     24.5 % |      7 989 306 |     24.9 % |
| `handle-scoped-shim-internal`                                          |      1 902 760 |      6.0 % |      1 943 774 |      6.1 % |
| **= shim's own I/O (lower bound)**                                     |      9 630 529 | **30.5 %** |      9 933 080 | **30.9 %** |
| `handle-scoped-spawn-image` (page-ins of `as`/`cc1`/`gcc` images)      |        415 369 |      1.3 % |        432 211 |      1.3 % |
| `spawn-image` (kernel image open, creator's context)                   |        165 162 |      0.5 % |        171 802 |      0.5 % |
| `loader-image` (materialized `0-nim.exe` copies, shim DLLs)            |          6 594 |     0.02 % |          6 118 |     0.02 % |
| `shimmed-unhooked-other` — **all** interpose-backstore paths           |          6 377 |     0.02 % |          5 005 |     0.02 % |
| `handle-scoped-unnamed` — **all** interpose-backstore paths            |          2 980 |     0.01 % |              0 |            |
| `startup-directory`                                                    |             28 |            |            122 |            |
| `unshimmed-in-sandbox-tree`                                            |          **0** |            |          **0** |            |
| **= never entered a hook**                                             |        596 510 |  **1.9 %** |        615 258 |  **1.9 %** |
| outside the tree (`MsMpEng.exe` 26–28 k, `svchost.exe` 240) + plumbing |         26 368 |      0.1 % |         27 911 |      0.1 % |

Ranked by operation count, the causes of traffic that never entered a hook
are: (1) the kernel's page-ins/queries on spawned toolchain images (1.3 %),
(2) the kernel's image open itself, in the creator's context (0.5 %),
(3) sandboxed `git`/`cc1`/`gcc`/`bash` naming paths **inside the interpose
backstore** (0.02 %, incidental findings), (4) loader-mapped images — the
materialized copies of workspace executables and the injected shim DLLs
(0.02 %), (5) process-startup directory opens (< 0.001 %). **No unshimmed
process inside the sandbox tree reached the adapter, and no ordinary file or
directory was reached by an unhooked API in a shimmed process.** The
brief's candidate causes — "child processes without the shim", "specific
unhooked APIs" — measured at zero; "MSYS2 grandchildren missing the
directory" is real but is a _coverage_ hole of the net (Result 4), not traffic
the net absorbed.

The shim's-own-I/O share (30.5 %) is a **lower bound** for the same reason as
in Result 1: the walk also inflates rows credited as hook-classified, and the
handle-scoped `read_directory` / `get_file_info` on toolchain directories
(44 % of the total, 4.1 M `read_directory` alone) can only be joined by path.
The ablation below measures it directly.

**The Nim ablation.** Same command, same post-fix tree, with
`AGENTHARBORFS_INTERPOSE_SHIM_PATH` pointing at the measurement-only shim that
gates the classifier's `GetLongPathNameW` on `~` (Result 2). Every phase exited
0 and the workspace stayed clean (the harness's `workspace modified` check
fired in none of the three runs). The shim logged the same **3 569 554**
`shim:GetLongPathNameW` calls in both runs — the same classification work,
only the walk removed:

|                                            | shipping (post-fix) | `GetLongPathNameW` gated |      change |
| ------------------------------------------ | ------------------: | -----------------------: | ----------: |
| **adapter operations**                     |      **32 108 657** |            **1 695 280** | **−94.7 %** |
| `get_file_info`                            |          11 453 557 |                  727 583 |     −93.6 % |
| `get_security_by_name`                     |           8 615 224 |                  502 049 |     −94.2 % |
| `open`                                     |           6 897 881 |                  279 966 |     −95.9 % |
| `read_directory`                           |           4 917 529 |                      104 |    −100.0 % |
| `read`                                     |             221 543 |                  182 655 |     −17.6 % |
| hook-classified (census join)              |          21 532 408 |                1 353 919 |             |
| never entered a hook                       |             615 258 |                  233 361 |             |
| bench wall-clock (instrumented, see below) |           1 904.9 s |                  939.4 s |       0.49× |

So on the whole bootstrap **~95 % of all adapter operations are the
classifier's walk** — including most of what the join had to credit as
hook-classified or as image page-ins, because the walk's directory
enumerations and repeated opens inflate those rows too. What is left is
~1.36 M operations of genuine § 5.10 hand-back and ~0.23 M of image/loader
residue. The wall-clock pair is from two consecutive runs with identical
instrumentation (census, counters and per-hook logging all on) and is quoted
only as indicative: one pair, ±25 % spread (hazard 1), instrumented — but a
halving is well outside that spread.

#### Result 4 — the § 5.8 net did not cover MSYS2 grandchildren; fixed

`PROVED`, and this settles the 2026-09-17 entry's "`PROVED` § 5.8 coverage
hole". With the new `device-map status` line, the pre-fix Nim run shows
**700 of 6 034 shim instances (11.6 %) `not-configured`** — every one an
MSYS2/Cygwin program (`bash.exe` 453 — fork children included —
`cygwin-console-helper.exe` 157, `mkdir.exe` 15, `cut` 13, `date` 10, `grep`,
`rm`, `tr`, `awk`, `du`, `head`, …) — while the native `gcc.exe`/`cc1.exe`
beside them were `bound`. (Counted per shim instance, not per pid: 1 421 pids
carried more than one log file in that run, and a per-pid tally undercounts —
an early draft said 231 of 2 202, and the fix commit's message repeats that
undercount.) MSYS2 builds a Cygwin
child's environment block itself and drops `AGENTHARBORFS_DEVICE_MAP_DIRECTORY`,
exactly as the 2026-09-17 entry inferred; the net therefore did not cover that
whole class, and an unhooked syscall there resolved `D:` to the host volume.

The fix is the one line that entry deferred: `ENV_DEVICE_MAP_DIRECTORY` added to
`process_hooks::PROPAGATED_ENV_VARS`. It grants nothing a process could not
already name — the bind opens the directory `DIRECTORY_TRAVERSE`-only and the
launcher owns every object in it. Regression coverage, both proven to fail
without the fix:

- unit: `the_device_map_directory_is_reinjected_into_a_stripped_child_environment`
  (`process_hooks.rs`), a caller-built environment block lacking the variable;
- e2e: `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified`
  asserts every shimmed process reports `status=bound`. Against the pre-fix shim
  it **fails**: `pid=19376 image=true.exe device-map status=not-configured`
  (`just test-rust-package-focused ah-cli --test
sandbox_workspace_agentharborfs_windows escape_census`); with the fix, 7/7 pass.

Effect on the whole build (post-fix Nim census, same command, Result 3's
table): **6 034 of 6 034 shim instances `bound`**; adapter operations
31 534 829 → 32 108 657 (+1.8 %, the newly covered MSYS2 processes' own
traffic now reaching the adapter); the cause composition is unchanged to
within 0.4 points, and `unshimmed-in-sandbox-tree` stays 0. The Windows
AgentHarborFS sandbox e2e suite with the fix: 42 of 45 pass; the 3 failures
(`…_git_clone_creates_refs_directory`, `…_git_clone_existing_empty_directory`,
`…_safety_net_off_bypasses_the_adapter_entirely` — its "pass-through > 50 % of
adapter time" guard read 21–23 %) **fail identically with the fix ablated and
with the shim built from the pre-census base commit `12927fde6`**
(`AGENTHARBORFS_INTERPOSE_SHIM_PATH` pointed at it; `git`: `fatal: unable to
get current working directory`), so they are pre-existing on this tree and
host, not caused by this change. Not investigated here.

#### Result 5 — the same walk dominates the shipping WinFsp transport

`PROVED` for one workload. The interpose shim is injected into
`agentharborfs-winfsp` sessions as well (§ 5.10: "The same shim DLL is
injected into WinFsp-transport sessions"), and the 2026-09-17 entry measured
the two arms issuing identical adapter loads (433 756 vs 433 805) without an
explanation. Same `gcc` probe, `--fs-snapshots agentharborfs-winfsp`
(`PROVIDER=agentharborfs-winfsp census-run.sh …`):

| WinFsp transport         | adapter ops | `read_directory` | `get_security_by_name` | `open` | `read` |
| ------------------------ | ----------: | ---------------: | ---------------------: | -----: | -----: |
| shipping shim            |  **33 768** |            4 306 |                  9 104 |  6 315 |  1 443 |
| `GetLongPathNameW` gated |   **3 435** |                0 |                    844 |    317 |  1 425 |

**−89.8 %** on the transport that ships, workload succeeding — within 2
operations of the interpose arm in both columns. The classifier's walk is
therefore not an interpose-mode artifact: it is the bulk of the shipping
posture's adapter traffic for this workload too, and the lever in the
recommendation below applies to the product, not only to the instrument.

#### Recommendation for the map-target redesign

`INFERRED` from the measurements above; nothing below is implemented.

1. **Hook coverage does not need material extension.** Across a whole Nim
   bootstrap — ~6 000 shimmed process instances, csources clone, ~1 000
   compiler invocations, git, the MSYS2 userland — no unshimmed sandbox
   process and no unhooked API family reached the adapter. What never met a
   hook is image traffic the kernel performs on the creator's behalf, the
   loader mapping images that exist before any hook does, startup-directory
   opens, and a 0.02 % sliver of backstore-path re-opens. That residue is
   bounded and nameable, which is exactly the precondition the map-target
   redesign needs.
2. **But do the classifier fix first — it is most of the bill and needs no
   redesign.** _(Done 2026-09-24 — see that entry. The design shipped is not
   the `~` gate below but root-aligned alias resolution against the host
   volume, which also covers custom 8.3 names and fixed a blacklist bypass.)_ The single largest mechanism the net absorbs is the shim's own
   `GetLongPathNameW` walk (gating it removed 89.8 % of a `gcc` compile's
   adapter operations and 94.7 % of a whole Nim bootstrap's, with the build
   still succeeding and the workspace still clean). The same gate removed 89.8 % on the
   shipping WinFsp transport (Result 5), so this is a product fix, not only an
   instrument fix. Candidate: call it only
   when a component can be a short name (contains `~`), or on a volume with
   8.3 generation disabled not at all, or respell the classifier's own call
   past the map (the volume-GUID form § 5.10 already uses). This touches the
   workspace-membership check's handling of short names, so it deserves its
   own change, review and the census e2e test as its gate — not a ride-along
   here. It also makes § 5.10's opt-in respelling worth re-measuring, because
   the walk it could never reach would be gone.
3. **Then the map-target redesign becomes viable** — point the map at an
   unreachable target so it fails closed again, and respell at
   `CreateProcess` so the kernel's image open of a `D:`-resident child
   resolves on the host (the page-ins follow the handle). The census says
   what that must cover and nothing more: (a) the child image open inside
   `NtCreateUserProcess`; (b) the injected shim DLLs and materialized
   executables, which live on `D:` in this layout; (c) the startup
   directory; (d) whatever makes sandboxed `git`/`cc1` name backstore paths
   (incidental findings). Everything else is already hook-classified and
   would reach the host through § 5.10 respelling. The census e2e test is the
   natural regression gate: its assertion 4 already enumerates the allowed
   residue.
4. **Keep the net ON meanwhile**, now that it covers MSYS2 processes too
   (Result 4). The residual limit § 5.8 states — coverage equals shim
   _injection_ coverage — held: every sandbox process that reached the
   adapter had a shim.

#### Corrections to earlier entries (each also annotated in place)

- **O3 is refuted as stated.** "Most of the taxed operations are not visible to
  path hooks": the operations missing from the hook log were overwhelmingly the
  **shim's own** `GetLongPathNameW` walk, not the kernel's image traffic. The
  kernel's image open and page-ins are real but are 1.8–4.2 % of adapter
  operations (Results 1, 3).
- **R3's measurement stands; its explanation does not.** Respelling the final
  call did not help because the classifier's walk — which runs _before_ the
  respelling, through the map — was left in place, not because the traffic was
  invisible to hooks.
- **The drive-letter discriminator** (2026-09-17, later) is still right that
  `D:`-resident children are expensive and `C:`-resident ones are not, but its
  mechanism was "image/DLL resolution through the redirected letter". It is
  mostly the classifier walking every `D:` toolchain path each process names.
- **The "~2517 operations per `gcc` spawn … overwhelming majority image/DLL
  resolution"** attribution, same entry, is corrected the same way.
- **`Local-Sandboxing-on-Windows.md` § 5.8 "Scope" and § 5.10 "Where the cost
  actually is"** made the same image-load claim and are corrected there.
- **The census module's own first draft** said "~433 000 adapter operations
  across one Nim bootstrap". 433 756 was the 2026-09-17 posture-_probe_ arm (50
  `gcc` spawns, 50 `true` spawns, 2×50 `test -f` and their mark sequences); a
  whole Nim bootstrap is ~31.5 M. Fixed before commit.

#### Incidental findings

- **`FindFirstFileW` on an exact name fails for later entries of a large
  pass-through directory.** In the sandbox, `FindFirstFileW("…\include\_mingw.h")`,
  `accctrl.h`, `basetsd.h` succeed and `gdiplus.h`, `stdio.h`, `zmouse.h` fail with
  `ERROR_FILE_NOT_FOUND` (2) — the directory has 1 911 entries; the same calls
  succeed on the host. `GetLongPathNameW` fails the same way (it uses the same
  lookup), so the classifier's walk also usually **fails** and falls back to the
  un-resolved path — paying the full cost for nothing. `INFERRED` mechanism: the
  adapter's `read_directory` for `BranchPassthrough` (`list_passthrough_dir` /
  `emit_dir_entries`) ignores the pattern and pages by a byte-order marker, and
  the WinFsp FSD's handling of a non-wildcard pattern across buffers does not
  reach entries past the first buffer. Not fixed; needs its own test.
  _(Mechanism `PROVED` and fixed 2026-09-24: it was not the pattern handling
  but a false end-of-directory marker written into every full buffer. See
  that entry.)_
- **Sandboxed `git` names interpose-backstore paths.** 9 357 Nim-run operations
  (0.03 %) are unlogged opens/queries of `D:\AgentHarbor\agentharborfs-backstores\
interpose-sessions\…\.git\config`, `tmp_pack_*`, `*.gch` by `git.exe`, `cc1.exe`,
  `mkdir.exe` — objects whose real path only the forwarded handle knows. They
  resolve read-only through the map. `INFERRED`: the shim's forwarded-handle
  bookkeeping re-opening by backstore path; with the net OFF they would reach the
  real backstore. Not investigated further.
- **Windows Defender** (`MsMpEng.exe`) opens every newly executed image through
  the mount: 26 066 operations (Nim run), all `gcc.exe`/`cc1.exe`/`as.exe`.

#### New measurement hazards (fold into the list)

20. **Any `just test-*` recipe kills a bench running in the same worktree.**
    `scripts/cleanup-test-processes.sh`'s Windows startup sweep terminates every
    `ah.exe`, `agentharborfs-winfsp-host.exe` and `agentharborfs-daemon.exe` whose
    image is inside the worktree. A census bench died at 395 s with exit
    `4294967295` this way. Never run a `just test-*` target while a bench cell
    from the same checkout is running.
21. **Debug `ah` injects the RELEASE shim.** `find_shim_library` searches
    `target/release` before `target/debug`, so `just test-rust-package-focused
ah-cli …` uses `target/release/agentharborfs_interpose_shim.dll` whenever one
    exists. Rebuild the release shim (not only `build-interpose-test-binaries`)
    before trusting an e2e result; hazard 3 is the same trap from the other side.
22. **An `ah`-spawned host dies without a final flush.** `ah` stops its WinFsp
    host with `TerminateProcess`, so the counters and census lose their last
    interval. End a workload with a few seconds' idle (or use a dedicated
    `WinFspHost`, as the e2e test does) before reading either.
23. **A reused `AGENTHARBORFS_FUSE_MOUNT_POINT` merges sessions.** Two sandboxes
    pointed at the same mount point share one host, one census and one counters
    file (a probe landed in the Nim census this way). Each session is its own
    branch; `bench/escape_census.py --branch <id>` separates them and the tool
    warns when a census spans more than one.
24. **MSYS2 splits `D:/…` PATH entries at the colon.** Prepend `$(cygpath -u …)`,
    and verify `command -v` — a `D:/…` entry silently let the dev env's `C:` gcc
    win.

#### Where I may be wrong

- Handle-scoped callbacks carry no pid, so they are joined by path across all
  processes — the lenient direction; the ablation, not the attribution, is the
  measurement to trust for the classifier's share.
- The ablation gates on `~`. Custom 8.3 names without `~` exist only if an
  administrator set them (`SetFileShortNameW` needs `SeRestorePrivilege`), and the
  Dev Drive under test (ReFS) has no 8.3 names at all; on an NTFS volume with 8.3
  generation enabled the gate is still correct for auto-generated names. The
  ablation was measured, not shipped. _(2026-09-24: what shipped instead covers
  custom names too — see that entry.)_
- `startup-directory` is a shape (open-only, a workspace directory, no hook
  named it), matched to "the process's current-directory handle" by inference:
  one or two such rows per process, on the workspace root or the directory the
  shim materialized an executable into.
- One workload (plus the probes). `bench-llvm-subset` was not run.

### 2026-09-24 — The classifier stops walking paths through the map; a short-name blacklist bypass closed

**Goal.** Remove the dominant source of adapter traffic the 2026-09-23 census
found — the shim's own `GetLongPathNameW` walk, ~90 % of a `gcc` compile's and
~95 % of a Nim bootstrap's adapter operations on **both** transports — without
weakening what the call was there for: an 8.3 short spelling
(`D:\PROGRA~1\…`, `C:\Users\ZAHARY~1\…`) must not let a path escape its § 5.2
classification. Fix or precisely document the exact-name `FindFirstFileW`
defect found beside it.

**Machine state.** Windows 11 Pro 26200. `D:` ReFS Dev Drive with 8.3
generation disabled (`fsutil 8dot3name query D:` → volume state 1), 52–57 GB
free; `C:` NTFS with 8.3 generation **enabled** (volume state 0), ~390 GB free.
**Foreign load was heavy the whole session**: `Win32_Processor` load 70–100 %
before every run (a WSL VM, `vmmemWSL`, and a sibling worktree
`D:\ah\installer` compiling and running `ah-rest-server` test binaries), so
hazards 1–2 apply to every wall-clock figure below with more force than usual.
Release `agentharborfs_interpose_shim.dll`, `agentharborfs-winfsp-host.exe`,
`agentharborfs-daemon.exe` rebuilt from this tree before every measured run
(mtimes checked; `ah.exe` release 10:53 matches `HEAD` 3097661e7 plus a
comment-only change). A **pre-fix** set — shim, host and daemon built from
`3097661e7` in a scratch worktree into its own target dir — was used for every
"before" figure.

#### What the call was actually doing, in source

`PROVED`. `canonicalize_for_daemon` (`agentharborfs-interpose-shim/src/windows/mod.rs`)
called `get_long_path_name` on every path it produced, and that helper called
`GetLongPathNameW` twice (size query, then fill). `workspace_absolute`,
`is_outside_workspace_fs_path` (twice more), `is_workspace_ancestor_dir` and
`host_path_exists` each call `canonicalize_for_daemon`, so one hook often
canonicalised the same path three to five times. Three further facts, none
recorded before:

1. **The blacklist, carve-out and overlay tests never canonicalised at all.**
   `is_blacklisted` / `is_carveout` / `is_overlay_cache` compared the caller's
   _raw_ spelling lexically. A short spelling of a blacklisted directory was
   therefore not blacklisted — see the security result below.
2. `GetLongPathNameW` fails when any component does not exist, i.e. on every
   fresh create, and the code then used the unresolved spelling.
3. Through the adapter its exact-name lookups also failed in large
   pass-through directories (the `FindFirstFileW` defect, fixed below).

So the walk was expensive _and_ not the security property it was believed to
be.

#### The design, and why it is exact

`PROVED` by construction and by the tests below; implemented in the new
`crates/agentharborfs-interpose-shim/src/windows/short_names.rs`.

A component `c` at position `i` can change a classification only if the
components before it already name a root's first `i` components, `c` differs
from that root's component `R[i]`, and `c` is nevertheless another name of
`R[i]`. Names are unique across a directory's long and DOS namespaces (NTFS
refuses a collision with either), so "another name of `R[i]`" means exactly "the
DOS alias of `R[i]`". Hence:

- components that agree with a root cost nothing, and a component where the
  path leaves every root cannot matter unless it is **8.3-shaped** (≤ 8 chars,
  optional ≤ 3-char extension; over-inclusive on purpose);
- when it is, the question "what is `R[i]`'s DOS alias?" is asked **once per
  root prefix per process** (cached) with `FindFirstFileW(R[..=i])` →
  `cAlternateFileName`. That covers auto-generated aliases (all contain `~`)
  **and** administrator-assigned custom ones (`SetFileShortNameW` needs
  `SeRestorePrivilege`), which the `~` gate measured on 2026-09-23 would have
  missed;
- the question goes to the **host volume**: a redirected drive letter is
  respelled to its pre-redirect `\\?\Volume{…}` name
  (`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`, the § 5.10 identity), which misses
  the private device-map directory. Roots are host objects the sandbox cannot
  rename, so the host is the authority on their names — and no lookup reaches
  the adapter;
- two refinements close the remaining gaps: a root component that did not
  exist when asked about is asked again for a `~` spelling (a blacklisted
  `%USERPROFILE%\.aws` created later gets an auto alias with `~`), and a root
  component whose parent cannot be listed (`FindFirstFileW` needs
  `FILE_LIST_DIRECTORY`; traversal does not) is compared by **file identity**
  (both spellings opened with `FILE_FLAG_OPEN_REPARSE_POINT`, volume serial +
  file index compared);
- roots published in short form (`C:\Users\LONGUS~1\…`, e.g. from a short
  `%TEMP%`) are resolved to long form once, when the root table is built;
- below a daemon-mediated root (workspace, overlay cache, backstore) a
  remaining `~` component is resolved per call, uncached, so one host object
  reaches the daemon under one key. That is consistency, not security — both
  spellings are inside the workspace.

The root predicates now test the caller's raw spelling against the published
roots (unchanged, so nothing that matched before stops matching) **or** the
classification spelling against the roots' long spellings. All file-system
calls run under a `stackable_hooks::HookGuard`, so they reach the real APIs
whatever context the classifier is called from. Each lookup is logged as
`hook=shim:short-name-lookup raw=<spelling opened>`, which `bench/escape_census.py`
and the e2e census helpers attribute exactly like the old
`shim:GetLongPathNameW` lines (both names are accepted).

Out of scope, and unchanged from before: junctions, symbolic links, hard links
and Win32 trailing-dot/space stripping are _other_ aliasing mechanisms;
`GetLongPathNameW` did not resolve them either.

Two propagation holes on the same path were closed: MSYS2 grandchildren lost
`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES` (their lookups would have gone through
the map, and — independently — they could not classify `\??\Volume{…}`
spellings of workspace paths, § 5.10's "re-entry is classified" requirement)
and `AGENTHARBORFS_INTERPOSE_OVERLAY` (their `--overlay` roots degraded to
read-only passthrough). Both are now in `process_hooks::PROPAGATED_ENV_VARS`
(unit test `classifier_inputs_are_reinjected_into_a_stripped_child_environment`).

#### Security result: a short spelling of a blacklisted file was readable

`PROVED`. `e2e_windows_sandbox_interpose_short_name_spellings_classify_like_long_ones`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`) puts a
workspace, a `--blacklist` directory and an outside directory with long names
under `%LOCALAPPDATA%\Temp` (`C:`, 8.3 on; the suite's `%TEMP%` is on `D:`,
which has none — new hazard 25), runs the sandbox with the § 5.8 net **off**
so the shim is the only isolation mechanism, and probes each class through
its short and long spellings with MSYS2 `cat`/`echo >` and with native
`cmd /c type`:

| probe                                                                    | pre-fix shim (`3097661e7`)                   | this change                |
| ------------------------------------------------------------------------ | -------------------------------------------- | -------------------------- |
| `cmd /c type C:\…\AHBD64~1\BLACKL~1\secret.txt`                          | **`READ_OK:…:SHORT_NAME_BLACKLIST_PAYLOAD`** | `READ_DENIED`              |
| same, long spelling                                                      | `READ_DENIED`                                | `READ_DENIED`              |
| MSYS2 `cat` through the short spelling                                   | `READ_DENIED` (see below)                    | `READ_DENIED`              |
| write through the workspace's short spelling, read back through the long | ok, one object, host clean                   | ok, one object, host clean |
| read outside through short spelling (native and MSYS2)                   | ok                                           | ok                         |
| write outside through either spelling                                    | denied, host clean                           | denied, host clean         |

Command: `scripts/run-test-suite.sh scripts/rust-test-binary-env.sh bash -c
'… cargo nextest run -p ah-cli --test sandbox_workspace_agentharborfs_windows
--profile single -E "test(short_name)"'`, once with
`AGENTHARBORFS_INTERPOSE_SHIM_PATH` pointing at the pre-fix release shim
(fails with the payload printed) and once without (passes). MSYS2 `cat`
masked the hole: its shim log shows the short-spelled `NtCreateFile` passed
through (`req=passthrough outcome=ok` — the leaking open) and msys-2.0 then
re-opening the file under the long name the handle reports, which the
lexical blacklist caught. A native reader opens once. The probe's
`outside-short-native` read is its non-vacuity check: an early draft of this
test built the native path inside the bash script, the MSYS2 runtime's
command-line parser collapsed its `\\`, `type` was handed
`…\BLACKL~1secret.txt`, and every native probe was "denied" for the wrong
reason until that check caught it (new hazard 26).

#### The FindFirstFileW defect: a false end-of-directory marker

`PROVED` (source-level, cited to WinFsp v2.0 `fsop.c` / `dirctl.c` / `dirbuf.c`
/ `memfs.cpp` and winfsp-rs 0.11.3), and fixed. The 2026-09-23 guess
(pattern handling) was wrong. `emit_dir_entries`
(`agentharborfs-winfsp-host/src/main.rs`) called `DirInfo::finalize_buffer`
— `FspFileSystemAddDirInfo(NULL, …)`, documented as "an EOF marker for a
ReadDirectory operation" — **unconditionally**, including after
`append_to_buffer` failed on a full buffer. The marker needs 2 bytes, a failed
append leaves the cursor unmoved, so it nearly always fit: the FSD was told the
directory ended after the first ~64 KiB (65 520-byte buffer, ~511 entries of a
MinGW `include`). `dir` survived (every chunk it got had matches, so it asked
again with a marker); an exact-name query whose first chunk had no match got
`STATUS_NO_SUCH_FILE`. WinFsp's `memfs` writes the marker only after its
enumeration completes. The fix returns on a full buffer without a marker.
Unit tests `paging_a_large_directory_loses_nothing_and_ends_only_at_the_end`
(2 000 entries paged through FSD-sized buffers, decoded the way the FSD
decodes them: every entry exactly once, the end marker only in the last reply,
≥ 3 replies) and `a_reply_filled_exactly_is_followed_by_an_end_marker_alone`.
With the fix ablated (`break` restored) the first fails.

After the classifier change the defect is no longer on the classifier's path
(its lookups go to the host), but it broke every sandboxed exact-name lookup
in a large pass-through directory (`if exist`, `GetLongPathNameW` by
applications, Git's `mingw_getcwd`). **Not fixed, recorded precisely:**
`list_virtual_root`, `list_branches` and `list_branch_path` have the same
unconditional `finalize_buffer`; the first two only matter past ~500 entries
(branches), but `list_branch_path` — the workspace/overlay listing — also
advances `FsCore::readdir`'s cursor for the entry that failed to fit, so
removing its false marker alone would drop one entry per page; it needs a
snapshot-and-resume rewrite like `emit_dir_entries`. The adapter's
`get_dir_info_by_name` is dead code (`PassQueryDirectoryFileName` is not set),
which is why each exact-name lookup costs a full host `read_dir` per page.
_(All three fixed later the same day, with one shared paging routine — see
the next entry.)_

#### Result 1 — a `gcc` compile

`PROVED`. `e2e_windows_sandbox_classifier_does_not_walk_paths_through_the_adapter`
(new): dedicated host with fresh op counters, the census test's
compile + link + run workload, both transports, § 5.8 net on:

| `gcc` compile + link + run                       | `read_directory` | `get_security_by_name`+`open`+`get_file_info`+`read_directory` |          `open` |
| ------------------------------------------------ | ---------------: | -------------------------------------------------------------: | --------------: |
| 2026-09-23 census, shipping shim (interpose)     |            4 306 |                                                         32 318 |           6 314 |
| pre-fix shim, **this** host (interpose / winfsp) |  10 866 / 10 866 |                                                61 326 / 61 351 | 11 770 / 11 779 |
| this change (interpose / winfsp)                 |        **0 / 0** |                                              **2 315 / 2 315** |       345 / 345 |

The test's bounds are `read_directory ≤ 200` and the four-op sum ≤ 10 000; it
fails against the pre-fix shim (the middle row is that failing run). The
middle row is higher than the census's because the host's paging fix lets
`GetLongPathNameW` enumerate _past_ the first buffer instead of failing early
— an old shim against the new host is therefore **not** a fair "before"
(new hazard 27). The census e2e test on the same workload: 3 793 adapter
operations — hook-classified 2 955, spawn-image 679, outside the tree 75,
loader-image 54, startup-directory 20, shim's own I/O **10** — against
33 766 on 2026-09-23.

That test also exposed a join-key bug the walk had been hiding: gcc's
`GetFileAttributesW("…\mingw64\bin\")` (trailing separator) and cc1's
`…\lib\gcc\` never matched the adapter's `\…\mingw64\bin`, and were credited
to "the shim's own I/O" only because they were ancestors of something the
classifier had canonicalised. With the walk gone they surfaced as 28 unhooked
operations. `drive_relative_key` (both the Rust test helper and
`bench/escape_census.py`) now drops trailing separators; unit-tested in both
(new hazard 28).

#### Result 2 — the Nim bootstrap, both transports

`PROVED`. `bash run-census.sh <tag> <provider>` (scratch): `python3
bench/ah_bench.py --projects nim-bootstrap --run-script <wrapper that runs
bench-nim-bootstrap.sh then idles 60 s> --sandbox yes --fs <provider>
--snapshot-modes none --warmup-level none --no-rebuild` with a private
`AGENTHARBORFS_FUSE_MOUNT_POINT`, `AGENTHARBORFS_WINFSP_OP_CENSUS`,
`AGENTHARBORFS_WINFSP_OP_COUNTERS`, `AGENTHARBORFS_INTERPOSE_LOG=1` +
`AGENTHARBORFS_INTERPOSE_LOG_DIR`, `APPDATA`/`AH_HOME` in scratch; analysed with
`python3 bench/escape_census.py --census … --shim-logs … --counters …`. Every
phase exited 0, the harness's `workspace modified` check did not fire,
`census_dropped_ops=0`, 6 034 of 6 034 shim instances `bound`.

| adapter operations                               | 2026-09-23 shipping | 2026-09-23 `~`-gated ablation | **this change, interpose** | **this change, winfsp** |
| ------------------------------------------------ | ------------------: | ----------------------------: | -------------------------: | ----------------------: |
| **total**                                        |      **32 108 657** |                     1 695 280 |    **1 732 660** (−94.6 %) |           **1 729 109** |
| `get_file_info`                                  |          11 453 557 |                       727 583 |                    754 193 |                 751 766 |
| `get_security_by_name`                           |           8 615 224 |                       502 049 |                    505 340 |                 505 581 |
| `open`                                           |           6 897 881 |                       279 966 |                    284 125 |                 284 366 |
| `read`                                           |             221 543 |                       182 655 |                    185 947 |                 184 341 |
| `read_directory`                                 |           4 917 529 |                           104 |                    **132** |                 **132** |
| `write` / `create`                               |                   — |                             — |                2 174 / 749 |             2 174 / 749 |
| bench wall-clock (instrumented, one sample each) |           1 904.9 s |                       939.4 s |                  1 058.0 s |                 863.7 s |

No whole-bootstrap census exists for the WinFsp transport before this change;
that it was ~32 M too is `INFERRED` from the `gcc` probe, where the two
transports agreed within 2 operations before and agree exactly now. The
census/counter identity held to within 1 operation on four callbacks
(hazard 22).

The interpose decomposition now (was, 2026-09-23 post-fix, in parentheses):
hook-classified 1 428 488 = 82.4 % (21 532 408); **shim's own I/O 256**
(9 933 080); never entered a hook 276 573 = 16.0 % (615 258) — spawn-image and
its page-ins 256 535, startup-directory 9 608, loader-image 5 425,
`shimmed-unhooked-other` (the interpose-backstore re-opens) 5 005,
`unshimmed-in-sandbox-tree` **0**; outside the tree 27 343. The classifier made
**6 828** host lookups in total across 6 034 shim instances — about one per
process, every one through `\\?\Volume{…}`, none through a drive letter. The
walk's residue, "never entered a hook", is now the largest non-classified
share (16 %), which is the input the map-target redesign
(2026-09-23 recommendation 3) needs: essentially the kernel's image traffic.

#### Result 3 — whole-build wall-clock, the shipping posture

`PROVED` as measured, with a large caveat. `bash run-wall.sh <tag> <yes|no>
<providers> [CARGO_TARGET_DIR=<pre-fix target>]` (scratch): `python3
bench/ah_bench.py --projects nim-bootstrap --run-script
bench/scripts/builtin/bench-nim-bootstrap.sh --ah-binary
target\release\ah.exe --sandbox yes --fs
agentharborfs-interpose,agentharborfs-winfsp --snapshot-modes none
--warmup-level none --no-rebuild` — the `just bench-nim` cell body — with the
§ 5.8 net ON (the default, the shipping posture), no census, no counters, no
shim logging, a private `AGENTHARBORFS_FUSE_MOUNT_POINT` and scratch
`APPDATA`/`AH_HOME`; the "before" run with `CARGO_TARGET_DIR` pointing at the
pre-fix build (shim, host and daemon all resolved from it — checked in the
process table). The baseline is `--sandbox no --fs disable`. One sample per
cell, run back to back 19:35–22:05; every cell exited 0 and no `workspace
modified` warning fired.

| cell               | before (`3097661e7`) |         after |      change | vs in-place (448.3 s) |
| ------------------ | -------------------: | ------------: | ----------: | --------------------- |
| interpose, net ON  |            3 745.0 s | **1 214.1 s** | **−67.6 %** | 8.35× → **2.71×**     |
| **winfsp (ships)** |            2 520.1 s | **1 377.2 s** | **−45.4 %** | 5.62× → **3.07×**     |
| in-place           |                    — |       448.3 s |             | 1.00×                 |
| vanilla worktree   |                    — |       433.8 s |             | 0.97×                 |

**Caveat, stated before anything is concluded from it:** `Win32_Processor`
load was 96–100 % at the start of every cell — a WSL VM and a sibling
worktree's Rust test builds shared the machine throughout (hazards 1–2) —
and the four sandbox cells did not see the same foreign load. The
interpose-before cell in particular ran during the heaviest contention
(its `csources-build` phase alone took 1 718 s against 587 s for the
winfsp-before cell that followed). Read the table as "both transports got
substantially faster, roughly halving to thirding the tax", not as the
precise ratios; the 2026-09-17 matrix (net ON 6.50×, winfsp 6.38× on a
quieter machine) is the better "before" reference, and a contention-matched
rerun is owed. Per phase, after vs before (interpose / winfsp):
`csources-build` 286 / 368 s vs 1 718 / 587 s, `koch-boot` 312 / 340 s vs
844 / 606 s, `koch-tools` 434 / 381 s vs 848 / 1 071 s.

**Two earlier attempts hung and are excluded.** Both used `--sandbox both`,
launched from a detached `bash -l`; in both the interpose cell's top-level
MSYS2 `bash.exe` never ran a line of the script: it spun at 100 % of a core
in `msys-2.0.dll` initialisation (`msys_dll_init` → an exception →
Cygwin's signal handler waiting on the `sig` thread, which looped on
`SetEvent`; stacks from `cdb -pv`), the backstore stayed empty, and I killed
each after 20–45 min (by PID). It did not reproduce in 3 probes of the same
cell launched the same way with **either** shim (the backstore reached
2.1 GB within 120 s every time, `probe-cell.sh`), nor in the 11 plain
`ah agent sandbox -- bash …` probes, nor in the census runs. Cause
unknown; not attributable to this change on that evidence, but recorded
because a bench that hangs this way looks exactly like a slow cell
(hazard 29).

#### Regression coverage, with ablation results

- `crates/agentharborfs-interpose-shim/src/windows/short_names.rs` unit tests
  (fake namespace, deterministic): short spellings of workspace / blacklisted
  / not-yet-created paths resolve to the root spelling; siblings' short names
  stay outside; paths that cannot alias a root cost **zero** lookups; root
  answers are cached; custom `~`-less aliases; re-asking for a root component
  created later; identity fallback for an unlistable parent; roots published
  short; one daemon key inside the workspace. Plus
  `the_host_oracle_resolves_short_names_the_volume_generated`, against the real
  `C:` volume (`GetShortPathNameW` as the independent truth; skips loudly when
  no temp volume generates 8.3 names). With `resolve_short_names` ablated to a
  no-op, 7 of the 12 fail.
- `e2e_windows_sandbox_interpose_short_name_spellings_classify_like_long_ones`
  — fails against the pre-fix shim with the blacklisted payload printed.
- `e2e_windows_sandbox_classifier_does_not_walk_paths_through_the_adapter`
  — fails against the pre-fix shim (`read_directory=10866`).
- `paging_a_large_directory_loses_nothing_and_ends_only_at_the_end` — fails
  with the adapter fix ablated.
- `classifier_inputs_are_reinjected_into_a_stripped_child_environment`.
- `bench/test_escape_census.py`: `shim:short-name-lookup` attribution and the
  trailing-separator fold.

**Suites after merging `blocksense/dev` (2f7a9a389), release shim/host/daemon
rebuilt:** `agentharborfs-interpose-shim` + `agentharborfs-winfsp-host` lib/bin
tests 303/303; `ah-cli --test sandbox_workspace_agentharborfs_windows --test
sandbox_path_classes` 52/53 — the 3 failures the 2026-09-23 entry recorded as
pre-existing (`…git_clone_creates_refs_directory`,
`…git_clone_existing_empty_directory`,
`…safety_net_off_bypasses_the_adapter_entirely`) now pass; the one failure,
`e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises`
(a real `csources_v3` fetch + build; bash exits 1 right after `git fetch`),
**fails identically with the pre-fix shim**
(`AGENTHARBORFS_INTERPOSE_SHIM_PATH` = the `3097661e7` build), so it is not
caused by this change; not investigated further. Both logs show MSYS2
`git` opening `CONOUT$` and the shim resolving it to
`<workspace>\csources_v3\CONOUT$` (`req=FdOpen outcome=error:2`, 28× with the
old shim too): `is_win32_reserved_device` knows `CON` but not the console
names `CONIN$`/`CONOUT$`. Pre-existing, recorded, not fixed here.
`bench/test_*.py`: 78/78. Clippy on the touched crates: no new warnings.

#### New measurement hazards (fold into the list)

25. **The suite's `%TEMP%` has no 8.3 names.** `scripts/run-test-suite.sh`
    puts `TEMP`/`TMP` under `D:\ah-temp`, and `D:` (ReFS Dev Drive) generates
    no short names, so any test of short-name handling must put its fixtures on
    an 8.3 volume (`%LOCALAPPDATA%\Temp` on `C:` here) and skip loudly when
    there is none.
26. **The MSYS2 runtime collapses `\\` in a `bash -c` command line** before
    bash parses it. Build native (`\`-separated) paths completely outside the
    script and single-quote them; never join them in bash. Give every
    "denied" probe a sibling that must succeed, or a reader that never ran looks
    like a denial.
27. **An old shim against a new host is not "before".** The host's paging fix
    makes the old `GetLongPathNameW` walk enumerate further (`read_directory`
    4 306 → 10 866 for one `gcc`). Build the whole pre-fix set (shim, host,
    daemon) into its own target dir and point `CARGO_TARGET_DIR` at it —
    `ah` resolves shim, host and daemon through it
    (`crates/ah-cli/src/workspace_artifacts.rs`) — and pass
    `--ah-binary` to the bench so the harness does not look for `ah.exe` there.
28. **A lenient join hides join-key bugs.** Removing a large attribution class
    (the walk's ancestors) exposed a trailing-separator mismatch that had
    always misattributed rows. After changing what the shim does, re-read the
    residue before trusting the categories.
29. **A hung MSYS2 init looks like a slow bench cell.** Check the sandbox's
    interpose backstore (`--backstore-root` on the `agentharborfs-daemon`
    command line) and the top `bash.exe`'s child count: an empty backstore
    and no children after a few minutes is the hang described in Result 3,
    not a slow build.

#### Where I may be wrong

- The root alias cache is per process and never invalidated for existing
  root components. An administrator changing a root ancestor's DOS alias
  (`fsutil file setshortname`) during a session would not be seen until the
  next process. Roots are host objects outside the sandbox's reach, so the
  sandbox cannot cause this itself.
- A root component that did not exist when first asked about and then
  acquires a **custom** (`~`-less) alias mid-session is not re-asked; only `~`
  spellings trigger a re-ask.
- The identity fallback for unlistable parents is unit-tested against a fake
  namespace only; no e2e test creates a directory the test user cannot list.
- The WinFsp transport's own blacklist enforcement in the adapter
  (`deny_if_blacklisted`) is still lexical on the reconstructed host path. The
  shim now denies short spellings first in both transports, but a process
  without the shim reaching the adapter would not be covered. Not changed here. _(Fixed in the
  next entry: the adapter now resolves short spellings with the same rule.)_
- Only the `gcc` probe and the Nim bootstrap were measured;
  `bench-llvm-subset` was not run.

### 2026-09-24 (later) — Paging, the adapter's own short-name check, device names, and a test that compiled with the wrong gcc

**Goal.** Close the four defects the previous entry recorded but did not fix:
the adapter's three remaining listings that end a directory after one
buffer; the adapter's lexical-only § 5.2 blacklist; the shim not knowing
`CONIN$`/`CONOUT$`; and the pre-existing failure of
`e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises`.

**Machine state.** As in the previous entry (Windows 11 Pro 26200, `D:` ReFS
Dev Drive without 8.3 names, `C:` NTFS with them). Foreign load was heavy
throughout — `Win32_Processor` load 100 % with a WSL VM, Defender and a
sibling worktree's `cargo` builds — which matters for the one wall-clock
bound below (hazard 1). Release shim, host and daemon rebuilt from this
tree before every e2e run (mtimes checked).

#### 1. Directory paging: one routine for every listing

`PROVED`, fixed. `list_virtual_root`, `list_branches` and `list_branch_path`
(`agentharborfs-winfsp-host/src/main.rs`) each called
`DirInfo::finalize_buffer` — WinFsp's end-of-directory marker —
unconditionally, the defect `321d4ab17` fixed in `emit_dir_entries`. Two of
them were wrong in more ways than that, which is why the fix is a rewrite
rather than three deleted lines:

- **`list_branch_path`** (every workspace/overlay directory) walked
  `FsCore::readdir`'s _positional_ cursor. When an entry did not fit, the
  cursor had already moved past it, so removing only the false marker loses
  one entry per reply — measured, see the ablation below — and a restart on
  the same handle (`marker == NULL` after a previous enumeration, which
  `FindFirstFile` and `SL_RESTART_SCAN` issue) found the cursor exhausted and
  listed nothing.
- **`list_virtual_root`** emitted `.agentharborfs` and `branches` ahead of the
  FsCore root's entries whatever their order, so a reply ending on a
  workspace name that sorts before `branches` re-sent `branches` next time.
- **`list_branches`** resumed by finding the marker's position in
  `FsCore::branch_list()`, which iterates a `HashMap`: arbitrary order,
  reshuffled whenever a branch is created or deleted between replies.

WinFsp's contract (`winfsp.h`, `ReadDirectory`: "Files with names that are
greater than (not equal to) this marker (in the directory order determined by
the file system) should be returned"; `FspFileSystemAddDirInfo(NULL, …)` adds
the EOF marker; `memfs` writes it only after its enumeration completes) is a
_stateless, by-name_ resume. Every listing now builds its whole entry list and
hands it to one routine, `emit_dir_entries_after`, which sorts it, drops
repeated names, starts strictly after the marker and writes the end marker
only when the list is exhausted. `list_branch_path` takes the handle's listing
whole with a new `FsCore::readdir_snapshot` (the snapshot `opendir` fixed,
without moving the cursor). The control directory and the ghost/pass-through
listings go through the same routine, so there is one paging implementation
in the adapter.

Tests (`listing_paging_tests`, real `FsCore`, replies decoded the way the FSD
decodes them): the virtual root with 1 500 workspace entries plus one named
`branches`; `\branches` with 1 501 branches; a branch directory with 1 500
entries, paged twice on one handle (the restart); the control directory.
Each asserts every name exactly once, in order, over ≥ 3 replies, with the
end marker only in the last. **Ablation** (`ablate_paging.py`, pre-fix logic
behind the new signatures): all three listing tests fail — "got 1 [reply] —
the end-of-directory marker was sent early". With only the end marker fixed
and the cursor walk kept, the branch-directory test fails with "3 of 1500
entries never listed: header-00481.h, header-00963.h, header-01445.h" —
exactly one lost per full reply.

#### 2. The adapter's blacklist is no longer lexical-only

`PROVED`, fixed. The adapter classified every path with the lexical
`FsCore::classify_path_for_branch`, so `C:\…\AH-WIN~1\BLACKL~1\secret.txt`
was `ReadOnlyPassthrough` and `BranchPassthrough` re-opened the blacklisted
host file; inside the workspace, `<ws>\SECRET~1\key.txt` was `Workspace` —
readable _and writable_. Only the shim stood in front of that, and not
everything that reaches the adapter comes through the shim (the kernel's image
loads, loader activity before the shim attaches, processes it cannot be
injected into — see § 4 below — and any future hook gap).

The resolver moved out of the shim into a new crate, **`ah-win-short-names`**
(the rule, the root table, the alias cache, the fake-namespace tests, and the
raw `FindFirstFileW` / file-identity primitives). The shim keeps only its
in-sandbox oracle (hook guard, respelling past the device map, logging); the
adapter uses the crate's `DirectHostOracle`, because it runs outside the
sandbox and its drive letters are the host's. Every adapter classification now
goes through `classify_for_branch`, which resolves the host path against the
branch's policy roots (root tables cached per policy) and then classifies; that
covers `deny_if_blacklisted`, `deny_if_readonly_write` and the writable
carve-out test. The resolved spelling is used for the decision only; opens are
never rewritten.

Test: `short_spellings_of_blacklisted_paths_are_denied_without_the_shim` drives
the adapter directly with WinFsp-shaped virtual paths — no sandbox, no shim —
on a `%LOCALAPPDATA%\Temp` fixture (8.3 on): long and short spellings of a
blacklisted file outside the workspace and of one inside it must be denied for
reading and for writing; a non-blacklisted file through its short spelling
must stay readable and a workspace file writable. **Ablation** (speller
bypassed): fails at the first short spelling, "outside, short: reading
\branches\…\AH-WIN~1\BLACKL~1\secret.txt must be denied".

#### 3. Reserved device names: ask the OS, in both directions

`PROVED`, fixed. `is_win32_reserved_device` knew `CON`/`PRN`/`AUX`/`NUL`/`COM0-9`/
`LPT0-9` and applied the documented "NUL.txt is equivalent to NUL" rule. Both
halves were wrong on this host. Measured with `ntdll!RtlIsDosDeviceName_U`
(the function `RtlDosPathNameToNtPathName_U` consults when `CreateFileW`
converts a path) and confirmed with `cmd`:

| name                                                        | Windows 11 26200                        | old shim                    |
| ----------------------------------------------------------- | --------------------------------------- | --------------------------- |
| `CONIN$`, `CONOUT$`, `conout$`, `CONOUT$:`                  | device                                  | **file** (→ daemon, ENOENT) |
| `COM¹`, `LPT²`                                              | device                                  | file                        |
| `nul`, `con`, `NUL.` (trailing dot), `con` + trailing space | device                                  | device                      |
| `C:\dir\nul`                                                | device                                  | device                      |
| `nul.txt`, `con.txt`, `com1.log`, `NUL.tar.gz`              | **file** (`echo x> nul.txt` creates it) | **device** (passed through) |
| `C:\dir\con`, `C:\x\COM1`, `.\CONOUT$`                      | file                                    | device / file               |
| `COM0`, `LPT0`                                              | file                                    | device                      |
| `\\?\C:\nul`, `\??\C:\x\nul`                                | file (no Win32 parsing)                 | device                      |

The too-narrow half is the recorded `CONOUT$` symptom. The too-wide half is a
**sandbox escape with the § 5.8 net off**: a workspace `nul.txt` was passed to
the real `CreateFileW` and written to the host. The predicate now asks
`RtlIsDosDeviceName_U` for Win32 spellings, and for `\\?\`, `\??\` and `\\.\`
spellings accepts only a single reserved component directly under the prefix
(`\??\nul`, `\\.\CONOUT$`). Unit tests check each name against what
`CreateFileW` actually does on the running system (so they hold on any
Windows version), the console names, the superscript ports and the namespaced
forms; with the old predicate restored, 7 of them fail.
`e2e_windows_sandbox_interpose_reserved_stem_files_stay_in_the_overlay`
(net off, native `cmd` writes and reads `nul.txt`, `con.txt`, `aux.c`,
`com1.log` in the workspace) passes with this change and fails with the pre-fix shim
(`AGENTHARBORFS_INTERPOSE_SHIM_PATH` = the `3097661e7` release build, whose
reserved-name predicate is identical to the one this entry replaces; the
capture log confirms that DLL was injected): "ISOLATION VIOLATION — `nul.txt`
written inside the sandbox reached the HOST workspace". The MSYS2 `git`
`CONOUT$` opens are covered by the unit tests only: the suite's sandboxed
processes have no console, so an e2e probe could not tell a correct
pass-through from a failure.

Residual, recorded: a handle-relative NT open (`RootDirectory` + `nul`) names
a file, but the NT hooks rebuild it as a drive-letter path before classifying,
so it is judged by the Win32 rule; only `NUL`, which the OS reserves in every
directory, is affected.

#### 4. The parent-relative test compiled with FPC's gcc 2.95

`PROVED`: the test, not the product, was wrong; fixed without weakening it.
The recorded symptom ("bash exits 1 right after `git fetch`") was the
`set -e` exit; the captured stderr of the failing run shows the fetch and
checkout succeeding and then
`gcc.exe: c_code/1_2/@psystem@sexceptions.nim.c: No such file or directory`.
`build.sh` compiles with `CC=gcc`, and the first `gcc` on this host's PATH is
`D:\metacraft-dev-deps\fpc\3.2.2\bin\i386-Win32\gcc.exe` — `gcc --version`
prints `2.95`, `file` says `PE32 … Intel i386`, and **outside any sandbox** it
fails `gcc -c t.c` with `installation problem, cannot exec 'cc1'`. Inside
the sandbox it additionally runs without the 64-bit shim (Windows cannot load
a DLL of the other bitness) and therefore without the device map, sees the
host workspace instead of the overlay, and cannot find the checked-out file.
The same test file already knew this — `mingw_gcc()` exists because "the
machine PATH can carry an unrelated, ancient `gcc` (FPC's i386 2.95)" — and
`bench-nim-bootstrap.sh` prepends the DIY MinGW `bin` for the same reason;
this test was the one that did not. It now does exactly what the escape-census
test and the bench do: MinGW `gcc` first on PATH, and `WRONG_GCC` / exit 97 if
anything else still wins. The probe itself (`../bin/nim` materialising in the
overlay) is unchanged. With it the test passes: both targeted tests, 359 s wall
together, under 100 % foreign load. One earlier attempt in heavier load (a
sibling project's Nim compiles saturating the CPU) hit the test's 720 s nextest
budget mid-build; the rerun passed, and no timing conclusion is drawn from
either (hazard 1).

The 32-bit observation is not new — `bench-nim-bootstrap.sh` documents it
("Detours' fast-path … injection silently fails for cross-bitness targets …
Tracked for proper 32-bit shim DLL + tup-style cross-bitness injection") and
§ 5.8's residual limit covers processes the shim never loads into — but this is
the first time it was seen by accident in the suite. **It is also a sandbox escape, measured:** a throw-away probe
(not committed) ran `C:\Windows\SysWOW64\cmd.exe /c "echo WOW64> leak32.txt"`
from the sandboxed `bash` in the workspace. With the § 5.8 net **on** (the
default) and off alike, `leak32.txt` appeared in the **host** workspace. The
64-bit shim cannot load into a 32-bit process, the device map is bound by the
shim per process, so such a process has neither the hooks nor the map and sees
the host volume. § 5.8's "residual limit" paragraph covers this in principle,
but its practical reach is wider than that paragraph suggests: every x64
Windows ships a 32-bit `cmd.exe`, `powershell.exe` and friends in `SysWOW64`,
so an agent can leave the sandbox with one command. **Not fixed here** (out of
this change's scope): the options are a 32-bit shim with cross-bitness
injection (the bench script's tracked follow-up) or failing closed — refusing
to start a process the shim cannot be injected into, in the `CreateProcess*`
hooks and in whatever path Cygwin's fork-exec takes around them (the gcc 2.95
above was started without the hook logging a spawn at all).

#### Suites

Release shim, host and daemon rebuilt from this tree (mtimes checked), run
through `scripts/run-test-suite.sh` with nextest `--profile single`:

- `ah-win-short-names` + `agentharborfs-interpose-shim` +
  `agentharborfs-winfsp-host` (lib and bin tests): **310/310**.
- `agentharborfs-core --lib`: **237/237**.
- `ah-cli --test sandbox_workspace_agentharborfs_windows --test
sandbox_path_classes`: **54/54** in 385 s — including
  `…write_to_parent_relative_path_materialises`, the one failure the previous
  entry recorded, and the new `…reserved_stem_files_stay_in_the_overlay`.
- Clippy on the touched crates and the e2e test target: no new warnings.

#### New measurement hazard (fold into the list)

30. **"`gcc`" is whatever wins the PATH race.** This host's PATH carries
    FPC's 32-bit gcc 2.95 ahead of MinGW. Any test or bench step that says
    `gcc`/`CC=gcc` must pin the toolchain (`mingw_gcc()` in the e2e file,
    the PATH prepend in `bench-nim-bootstrap.sh`) and refuse to run with
    another, or a compiler failure is reported as a file-system one — and a
    32-bit tool in the sandbox is additionally outside it (§ 4 above).

#### Where I may be wrong

- The adapter's root tables are cached per distinct policy, the alias cache
  per process, with the shim's re-ask rule; an administrator renaming a root
  ancestor's DOS alias during a host's life would not be seen (same caveat as
  the shim's).
- The adapter's lookups run on WinFsp dispatcher threads. A root that lived
  _under the adapter's own mount point_ would make a lookup re-enter the
  adapter; no policy root does, and none should.
- `RtlIsDosDeviceName_U` is exported by `ntdll` but not in the SDK headers.
  It has been stable since NT, and the unit tests compare it against
  `CreateFileW`'s behaviour on the running system, so a change in either
  direction would fail them rather than go unnoticed.

### 2026-09-25 — The 32-bit (WOW64) sandbox escape is closed by failing closed

**Goal.** Close the confirmed escape the previous entry recorded but did not
fix: a 32-bit process started from inside the sandbox writes to the host
workspace, because a 64-bit shim cannot be injected into it and the § 5.8
device map is bound per process **by** the shim, so an un-injected process has
neither the hooks nor the map.

#### 1. The mechanism, pinned by measurement (not inference)

`PROVED`. The previous entry called this "a process the shim never loads into"
and left the spawn path unstated. It is now measured. A throw-away repro drove
the real `ah agent sandbox --fs-snapshots agentharborfs-interpose` with the
release shim of the current tree, running from the sandboxed `bash`:

```
C:/Windows/SysWOW64/cmd.exe //c "echo leak> leak32.txt"
```

With the pre-fix shim: `cmd` exits **0**, `leak32.txt` (6 bytes) appears in the
**host** workspace, and the sandboxed `ls` sees it too. Crucially, the shim's
own per-process log shows the spawn **goes through** the shim's
`agentharborfs_CreateProcessW` hook —

```
hook=CreateProcessW app="C:\Windows\SysWOW64\cmd.exe" … dlls=1 … req=ChildPropagate outcome=ok
```

— and Detours then takes its cross-bitness helper path (a `rundll32.exe` child
appears in the logs). So this is **not** a hook-coverage gap: the hook runs; it
just handed the 32-bit child to `DetourCreateProcessWithDllsW`, whose 64-bit DLL
cannot be injected into a WOW64 target, and the child ran anyway, unconfined.
That single fact is what makes the fix tractable — the enforcement point already
sees the spawn.

(The FPC `gcc` 2.95 the previous entry hit is the same class: a 32-bit tool.
After this fix a sandboxed step that accidentally runs it fails with the new
refusal, which is the correct outcome; the refusal log names the image so it is
diagnosable rather than a mysterious file-not-found.)

#### 2. The fix: refuse to run what cannot be confined

`PROVED`, fixed. Because a process the shim cannot be injected into can be
confined by neither mechanism, it is **not allowed to run**. The rule is
machine-exact and fails closed:

- **Shared predicate** — `ah_win_image::pe_arch::running_process_confinability`
  (dependency-free, so it links into the cdylib shim under the loader lock;
  unit-tested on every platform). It maps the `(processMachine, nativeMachine)`
  pair `IsWow64Process2` reports to `Confinable` / `Foreign{machine}`, comparing
  against this build's own machine (`host_machine()`). It is **machine-exact,
  not bitness-exact**: an ARM64 image is foreign to an x64 build even though both
  are 64-bit (`accepts_dll_for_host`, the launcher-stub predicate, collapses
  those and must not be used here — a comment says so). An UNKNOWN host, or an
  UNKNOWN effective machine, is `Foreign` — never a silent pass.
- **Shim** — `crates/agentharborfs-interpose-shim/src/windows/process_arch.rs`
  (`IsWow64Process2` FFI + `classify_process`) and the four process-creation
  hooks in `process_hooks.rs`. `CreateProcessW/A` and `CreateProcessAsUserW/A`
  now force `CREATE_SUSPENDED` (remembering whether the caller already asked for
  it), run the spawn, then `enforce_child_arch_gate`: a confinable child is
  resumed (unless the caller wanted it suspended) and success returned; a
  foreign / undetermined child — or a spawn Detours already terminated on a
  cross-bitness injection failure — is terminated, its handles closed, the
  caller's `PROCESS_INFORMATION` zeroed, and `0` / `ERROR_NOT_SUPPORTED`
  returned. There is no window in which the child runs: it is created suspended
  and killed before the first resume.
- **Launcher** — `crates/ah-sandbox-windows/src/child_arch.rs`
  (`confirm_child_is_confinable`), applied to the first sandboxed process in
  `run_in_job_object_with_dlls_and_device_map` (production) and in the three
  `launcher.rs` methods, after the suspended create and before `ResumeThread`;
  it returns a rich `Err` the CLI surfaces. `ah-cli` already resolved 32-bit
  launcher stubs to their 64-bit target and refused a foreign _top-level_
  program (`resolve_unhookable_launcher_stub`, `sandbox_shim_injection_blocker`);
  this covers the _descendants_, which is where the escape lived.

With the fixed shim, the same repro now prints `WOW64_REFUSED` / bash exit
**126**, no `leak32.txt` anywhere (host cwd or workspace), and the shim log
carries:

```
process gate: REFUSED image=C:\Windows\SysWOW64\cmd.exe reason=foreign architecture x86 (0x014c) pid=… — … terminating it before it runs
```

The 64-bit tools in the same probe (`bash`, `ls`, `head`) still spawn, inject
and run — their per-process shim logs are present — so the gate refuses only
what it must.

#### 3. Coverage: every creation path, covered or documented

| creation path                                                               | in reach of shim/launcher?                                                                                                                                   | status                                                                                                                                                                |
| --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CreateProcessW` / `CreateProcessA` (descendant spawns, incl. MSYS2 `exec`) | yes — hooked                                                                                                                                                 | **gated** (the measured escape)                                                                                                                                       |
| `CreateProcessAsUserW` / `AsUserA`                                          | yes — hooked (no injection, but gated)                                                                                                                       | **gated** (terminate foreign; these paths were passthrough before)                                                                                                    |
| First sandboxed process (`run_in_job_object_*`, `launcher.rs`)              | yes — launcher                                                                                                                                               | **gated**                                                                                                                                                             |
| Top-level program that is itself foreign / a 32-bit launcher stub           | yes — `ah-cli`                                                                                                                                               | already handled (`sandbox_shim_injection_blocker`, stub resolution)                                                                                                   |
| `WinExec` / `ShellExecute[Ex]`                                              | funnels through `CreateProcess*` **in the calling process**                                                                                                  | **gated** (via the hooks)                                                                                                                                             |
| Cygwin/MSYS2 `fork()` without `exec` (same-arch, unhooked child)            | not by arch — the child is the right machine                                                                                                                 | **documented gap** (resume_hook; unrelated to bitness)                                                                                                                |
| COM/WMI `Win32_Process.Create`, SCM services, Task Scheduler                | the creator is an unshimmed host process (`svchost`/`services`/`WmiPrvSE`), but the **client-side** activation runs in the shimmed process                   | **gated at the client chokepoint** (2026-09-30, below) — COM/`CoGetObject`/SCM refused, broker CLIs refused; residual (hand-rolled DCOM/RPC, MI/WSMan) → AppContainer |
| `PROC_THREAD_ATTRIBUTE_PARENT_PROCESS` re-parenting                         | the hooked `CreateProcess*` still runs in the caller, so the arch gate fires; injection into a child re-parented onto an unshimmed process is not guaranteed | **gated for arch**, injection caveat documented                                                                                                                       |

The gaps are the same direct-`Nt*`/unhooked-code residue § 1–2 of the spec
already accept for interpose mode; they are recorded precisely in the spec's new
§ 2.1 threat-model note and in § 5.8.

#### 4. Assessment: the "proper" fix (a 32-bit shim) — effort, risk, verdict

The alternative to failing closed is to actually **confine** 32-bit children: a
32-bit build of the shim plus a cross-bitness injector, so a WOW64 child is
hooked and device-map-bound like a 64-bit one. Assessed and **not implemented**;
fail-closed is the shipped behaviour. Why:

- **A second build target.** The shim would need building for
  `i686-pc-windows-msvc` as well, and the launcher would pass **both** DLL paths
  to `DetourCreateProcessWithDllsW`, which already selects the matching-bitness
  helper (`\syswow64\rundll32.exe` vs `\sysnative\…`). That is a build-system
  change (two cdylib artifacts, packaged side by side, discovered by
  `find_agentharborfs_interpose_shim`) and a Detours change: the vendored
  `detours-rs` must produce a **32-bit** `detours.lib`, which its `build.rs` is
  not known to do here.
- **The shim's whole dependency tree must cross-compile to x86.** On Windows the
  shim depends on `agentharborfs-daemon`, `agentharborfs-client`,
  `agentharborfs-proto`, `ah-ipc`, `ah-win-device-map`, `ah-win-short-names`,
  `detours-rs`, `windows-sys`. `agentharborfs-daemon` in particular pulls a large
  tree; getting all of it to build i686 is a yak-shave with unknown 32-bit
  incompatibilities.
- **Cross-bitness FD forwarding is the real risk.** The campaign's central
  performance property (T4) is that a forwarded handle is a real kernel handle
  `DuplicateHandle`'d from the **64-bit** daemon into the shim. Doing that into a
  **32-bit** WOW64 client is supported by the OS (handle values fit in 32 bits)
  but is exactly the kind of cross-bitness handle plumbing that is easy to get
  subtly wrong, and every T4/T8 correctness property would need re-proving for
  it. The § 5.8 device-map bind itself is low-risk (the NT API is available in
  WOW64 and `ah-win-device-map` is dependency-free), but the daemon IPC and
  handle duplication are not.
- **Test matrix doubles.** Every filesystem-isolation e2e would need a 32-bit
  spawn variant to have any value.

Verdict: multi-day, medium-to-high risk, and it touches the build system and the
transport's correctness core — not "small and safe". Fail-closed refusal is
correct, complete for the security property (an unconfinable child cannot run),
and cheap. If a real workload needs a sandboxed 32-bit tool, the tracked
follow-up (a 32-bit shim + cross-bitness injection, noted in
`bench-nim-bootstrap.sh`) is where it belongs; until then the refusal names the
image so the need is visible.

#### 5. Tests

- **Pure predicate** — `ah_win_image::pe_arch`:
  `running_process_confinability_is_machine_exact_and_fails_closed` (WOW64 x86 on
  x64 → foreign; native x64 → confinable; native ARM64 → foreign to x64;
  x64-under-ARM64-emulation → confinable; UNKNOWN host → foreign),
  `effective_machine_prefers_emulated_then_native`, `machine_labels_…`,
  `host_machine_is_a_concrete_machine_on_supported_targets`. `cargo test -p
ah-win-image`: 17/17.
- **Shim** — `windows::process_arch::tests::only_confinable_is_allowed_to_run`
  passes; the shim lib builds clean (release).
- **e2e** — `e2e_windows_sandbox_interpose_wow64_child_is_refused_not_leaked`
  (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`): runs
  `SysWOW64\cmd.exe` from inside the sandbox under **both** the net-ON default
  and net-OFF (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`), and asserts (a) nothing
  reaches the host workspace and (b) the creation is refused (a non-zero shell
  exit; `ERROR_NOT_SUPPORTED` underneath). Proven to fail before the fix — the
  manual repro above reproduced the leak with the pre-fix release shim
  (`EXITWOW=0`, host `leak32.txt`), and passes it with the fix
  (`WOW64_REFUSED`, host clean). The test skips (rather than asserts vacuously)
  if `SysWOW64\cmd.exe` is this host's own architecture.

### 2026-09-25 (later) — The backstore's path no longer leaks to any sandboxed process

**Goal.** Close the escape-census incidental finding that recurred in every
interpose run since 2026-09-23: sandboxed `git`/`cc1`/`bash`/`gcc` naming paths
**inside the interpose backstore**
(`D:\AgentHarbor\agentharborfs-backstores\interpose-sessions\…`) — 9 357 (pre-fix
census), 5 005 (post-classifier-fix census) operations the census attributed to
`shimmed-unhooked-other` / `handle-scoped-unnamed`. Determine whether it is a
path leak (an information leak, and a potential isolation bypass) or benign
mis-attribution; fix at the source with regression tests; and answer the
security question of whether a **write** can reach the backstore through such a
path.

**Machine state.** Windows 11 Pro 26200, `D:` ReFS Dev Drive (workspace **and**
backstore volume; 8.3 generation off), `C:` NTFS. Foreign load heavy throughout
(WSL VM, Defender, sibling `cargo` in another worktree), so this entry reasons
in **operation counts and API answers, never wall-clock**. Release shim, host
and daemon rebuilt from this tree before every run (mtimes checked); a pre-fix
release shim built from `ad0256fa9`'s tree into a scratch DLL was used for every
"before".

#### 1. What touches the backstore, and how each process learned the path

`PROVED` by a purpose-built in-sandbox probe (`namequery.exe` in the session
scratch; the committed `backstore_name_probe` is its e2e form) that opens a
workspace object and prints every name-returning API's answer, run under the
§ 5.8 net both ON and OFF. There are **two** distinct mechanisms, not one:

1. **Every handle/section name API answered with the backstore path.** A
   workspace open is served on a real kernel handle to the backstore copy of
   the file (reads clone/copy the lower file up first — so even an _unmodified_
   lower file is a backstore object), and the kernel names that handle by its
   backstore path. Measured answers, before this change, for
   `<ws>\sub\probe.c` (an untouched lower file):

   | API                                                                                                     | answer (pre-fix)                                                           |
   | ------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
   | `GetFinalPathNameByHandleW` `VOLUME_NAME_DOS`                                                           | `\\?\D:\…\sub\probe.c` (already rewritten by `handle_hooks` — correct)     |
   | `…` `VOLUME_NAME_GUID` / `VOLUME_NAME_NT`                                                               | `\\?\Volume{…}\…\sub\probe.c` / `\Device\…\…\sub\probe.c` (workspace — ok) |
   | `GetFileInformationByHandleEx` `FileNameInfo` / `FileNormalizedNameInfo`                                | **`\AgentHarbor\…\BS-x\sub\probe.c`**                                      |
   | `NtQueryInformationFile` `FileNameInformation` / `FileNormalizedNameInformation` / `FileAllInformation` | **the same backstore path**                                                |
   | `NtQueryObject` `ObjectNameInformation`                                                                 | **`\Device\HarddiskVolume7\AgentHarbor\…\BS-x\sub\probe.c`**               |
   | `GetMappedFileNameW` (`NtQueryVirtualMemory` mapped-name)                                               | **the same `\Device\…` backstore path**                                    |

   The census's backstore rows are these answers being _used_: a program that
   calls one of them and then re-opens by the returned name touches the
   backstore directly. It is a real **information leak** (§ 5.10: a sandboxed
   process must only ever see the virtual workspace; the backstore's on-disk
   layout, its location, and its sibling sessions under one
   `interpose-sessions\` directory are all disclosed) and a footgun (the
   re-opened name is no longer the workspace object the program meant).
   `GetFinalPathNameByHandleW` was the _only_ name API the shim had rewritten
   (2026-05-27 M3.6); the handle-based and object/section APIs were not.

2. **Children of a device-map-covered process were started _in the
   backstore_.** `process_hooks::backstore_current_directory_for_child` (added
   2026-05-29) launched a child whose logical cwd is a workspace subdirectory
   _in the backstore copy_ of that directory, unconditionally. With the § 5.8
   map bound (the default, and every native process in a normal run) this is
   both wrong and expensive: the child inherits the creator's device map, so the
   logical spelling already resolves into the branch; the backstore spelling,
   through that map, is a read-only view of an out-of-workspace path, so
   `CreateDirectory` failed `ERROR_ACCESS_DENIED` on **every** spawn into a
   subdirectory (the `failed to create backstore cwd … Access is denied`
   lines — 7 adapter ops each), and where the directory already existed the
   child's cwd — reported by `GetCurrentDirectoryW`, every relative open and
   every `getcwd` — was a backstore path. This is the mechanism behind the
   2026-09-23 census's `.git\config` / `tmp_pack_*` / `*.gch` backstore rows
   (children of MSYS2 `bash` that had _not_ bound the map: 276 of the 4 479 shim
   instances in the pre-fix Nim run injected a backstore cwd, every one an
   unbound `bash`).

Neither is benign; both are fixed at the source.

#### 2. The fix

`PROVED`, in a new `crates/agentharborfs-interpose-shim/src/windows/backstore_names.rs`:

- **Name rewriting.** A pure `BackstoreNames` translator (built from the
  session's `AGENTHARBORFS_INTERPOSE_BACKSTORE` / `…_WORKDIR` / `…_OVERLAY`
  roots) maps a backstore path back to the host object it stands for — a
  workspace object (`<backstore>\rel` → `<ws>\rel`) or an `--overlay` cache
  object (`<backstore>\cache\rel` → `X:\cache\rel`, the daemon's own layout,
  `vfs::fd_open_windows_resolve`). It rewrites, as UTF-16 splices that preserve
  a non-Unicode remainder and honour each API's overflow contract:
  `NtQueryInformationFile` (`FileName` / `FileNormalizedName` /
  `FileAllInformation` — covering `GetFileInformationByHandleEx` too, which
  lowers onto it), and new `NtQueryObject` (`ObjectNameInformation`) and
  `NtQueryVirtualMemory` (`MemoryMappedFilenameInformation`, the API under
  `GetMappedFileNameW`) hooks. A truncated kernel answer that _may_ be a
  backstore name is re-queried into a private buffer before judging, so a small
  caller buffer cannot hide a leak; a name that no longer fits its
  `UNICODE_STRING` fails closed (`STATUS_NAME_TOO_LONG`), never returning the
  backstore name. Device-name translation resolves the drive→device mapping
  through the same launcher-published § 5.10 identity the
  `GetFinalPathNameByHandleW` rewrite already uses (the kernel cannot answer it
  from inside the redirected device map). `RtlGetCurrentDirectory_U` (under
  `GetCurrentDirectoryW/A` and every CRT `getcwd`) is rewritten the same way,
  for the net-OFF child-cwd case below.
- **Child cwd.** `backstore_current_directory_for_child` now returns `None`
  when this process **is** covered by the device map
  (`child_needs_backstore_cwd`): the child then starts in the logical
  (workspace) directory, which the inherited map resolves correctly. The
  backstore cwd is used only with the net OFF / a `not-configured` / `failed`
  bind — where the logical directory may exist only in the overlay and the
  backstore copy is the only real directory that stands for it, and where the
  new `RtlGetCurrentDirectory_U` rewrite still reports the logical path.

#### 3. Result — the leak is closed on both postures

`PROVED` by the probe, same workload, fixed vs pre-fix release shim:

| answer for `<ws>\sub\probe.c`                         | pre-fix                                    | this change                  |
| ----------------------------------------------------- | ------------------------------------------ | ---------------------------- |
| `NtQIF(FileName/Normalized/All)`, `GFIBHEx(both)`     | `\AgentHarbor\…\BS-x\sub\probe.c`          | `\<ws>\sub\probe.c`          |
| `NtQueryObject`, `GetMappedFileNameW`                 | `\Device\…\AgentHarbor\…\BS-x\sub\probe.c` | `\Device\…\<ws>\sub\probe.c` |
| `GetCurrentDirectoryW` from a backstore cwd (net OFF) | `D:\AgentHarbor\…\BS-x\newdir\inner`       | `D:\<ws>\newdir\inner`       |

And on the small deterministic workload (a `gcc` compile-and-link plus MSYS2
`git status`/`git fetch` in nested directories, § 5.8 net ON, dedicated host,
census on): backstore rows **628 → 0** (5 005 → 0 operations); the
`failed to create backstore cwd` lines **many → 0**; the census's residue
composition otherwise unchanged and `unshimmed-in-sandbox-tree` still 0.

#### 4. The write-through security question: mediated, not a bypass

`PROVED`. A sandboxed program can still _name_ the backstore through the one
remaining vector — the `AGENTHARBORFS_INTERPOSE_BACKSTORE` environment variable
propagated to children — so the security question is answered directly: can a
**write** through a backstore spelling reach the physical backstore, bypassing
the daemon's overlay accounting? **No.** `workspace_absolute`
(`windows/mod.rs`) already calls `backstore_to_workspace_path` on every path it
canonicalises, so an open of `<backstore>\newdir\w.txt` — in DOS, `\\?\`,
`\\?\GLOBALROOT\Device\…`, `\\?\Volume{…}\` or MSYS `/d/…` form — is translated
back to `<ws>\newdir\w.txt` and routed through the daemon: the write lands in
the overlay (the sandbox sees it through the workspace; the host workspace stays
clean), identically with the pre-fix shim. Writes via a backstore spelling are
**mediated**, not a host escape. Confirmed net ON and net OFF.

#### 5. A separate, pre-existing escape found beside it (recorded, not fixed here)

`PROVED`, and confirmed pre-existing (reproduces identically with the pre-fix
shim, and this change does not touch `NtCreateFile` classification). A write to
a **workspace** path spelled through its NT **device** or **volume-GUID** name —
`\\?\GLOBALROOT\Device\HarddiskVolume7\…\sub\h.txt`,
`\\?\Volume{…}\…\sub\h.txt` — reaches the **host** workspace, bypassing the
overlay, under the net ON default (volume-GUID form) and net OFF (both forms).
`canonicalize_for_daemon` does not recognise the `GLOBALROOT\Device\…` /
`Volume{…}` spellings of the workspace volume (it converts only the plain
`\Device\…` / `\??\Volume{…}` forms via `nt_device_path_to_dos_path`), so the
path is passed through, and the § 5.8 map redirects only the drive **letter**,
not the underlying device — so the real host volume is reached. A sandboxed
process can learn the workspace's volume GUID from `GetFinalPathNameByHandleW`'s
`VOLUME_NAME_GUID` form, which the shim answers with the real identity, so this
is reachable, not theoretical. It is a § 5.2/§ 5.10 classification gap in
`canonicalize_for_daemon`, a different mechanism from the backstore leak, and
deserves its own change, review and the census/short-name e2e tests as its gate;
not fixed in this change.

#### Regression coverage, with ablation results

- `windows/backstore_names.rs` unit tests (pure, deterministic): volume-relative
  / DOS / NT-device backstore names → workspace names; overlay-cache objects →
  their own drive; names outside the backstore, sibling sessions, and
  leaf-name prefixes left alone; a workspace at a volume root joined without a
  doubled separator; a backstore at a volume root or without a drive refused;
  truncated answers judged conservatively; non-Unicode remainders spliced
  through unchanged; the three reply-buffer writers' overflow / `ReturnLength`
  contracts. `child_needs_backstore_cwd` unit test
  (`children_of_a_device_mapped_process_never_start_in_the_backstore`). With the
  `agentharborfs-interpose-shim` lib+bin tests: **325/325** (was 310).
- e2e `e2e_windows_sandbox_interpose_backstore_paths_never_leak_to_a_process`
  (`crates/ah-cli/tests/…`, new probe `backstore_name_probe`): opens a lower
  file, a copied-up file, a new file, a directory and a relative name (from a
  nested cwd), asserts **no** name-API answer contains `agentharborfs-backstores`
  and each still names the workspace object. Against the pre-fix release shim
  (`AGENTHARBORFS_INTERPOSE_SHIM_PATH` = the `ad0256fa9` build) it **fails**:
  "34 name-API answer(s) named the interpose backstore". With the fix, passes.
- Windows AgentHarborFS e2e suite (`sandbox_workspace_agentharborfs_windows`
  - `sandbox_path_classes`): **56/56, 0 skipped** (was 54/54), including the
    escape-census test and the parent-relative materialisation test.

#### Corrections to earlier entries

- **The 2026-09-23 and 2026-09-24 incidental finding "Sandboxed `git` names
  interpose-backstore paths … `INFERRED`: the shim's forwarded-handle
  bookkeeping re-opening by backstore path"** is corrected: it is two concrete
  mechanisms — the un-rewritten handle/section **name APIs**, and the
  **child-cwd** injection into the backstore for map-covered processes — both
  now fixed and regression-tested, not forwarded-handle bookkeeping.
- **2026-09-23 recommendation 3(d)** ("whatever makes sandboxed `git`/`cc1`
  name backstore paths (incidental findings)") is now answered and closed.

#### New measurement hazard (fold into the list)

31. **`AGENTHARBORFS_INTERPOSE_BACKSTORE` still names the backstore to children.**
    The name APIs no longer leak it, but the env var does, and a write through a
    backstore spelling is _mediated_ back into the overlay (§ 4). A future
    change that stops routing backstore spellings through
    `backstore_to_workspace_path` would turn that env var into a real write
    bypass; keep the mediation and the write-through test together.

#### Where I may be wrong

- The name rewriter's volume-relative answer (`FileNameInformation`) carries no
  volume, so it is implicitly the _workspace's_ volume. On the default
  placement (backstore on the workspace volume) that is also the handle's
  volume; on the `%TEMP%` fallback placement they differ, and a caller that
  pairs `FileNameInformation` with the handle's own volume serial would combine
  two objects' facts — still no worse than the backstore name, and
  `GetFinalPathNameByHandleW` (the API programs use for a full path) is answered
  correctly from the handle map regardless.
- The device→drive resolution for `NtQueryObject` / mapped-name answers depends
  on the launcher-published identity; an un-redirected backstore volume with no
  published identity would leave those two APIs unrewritten (they fail closed to
  the kernel's answer). The default placement publishes it.
- Measured on the small deterministic workload and the API probe only; no whole
  Nim bootstrap census was re-run for this entry (benchmarks were out of scope).

### 2026-09-25 (later still) — The volume-namespace spelling of a workspace path no longer escapes the overlay

**Goal.** Close the escape recorded (PROVED, pre-existing) beside the backstore
leak in the entry above, § 5: a **write** to a workspace path spelled through
its NT **device** or **volume-GUID** name reaches the **host** workspace,
bypassing the overlay, because the § 5.8 device map redirects only the drive
**letter** and the classifier did not recognise those spellings of the workspace
volume. This is a § 5.2 / § 5.10 classification gap, not a data-path bug.

**Machine state.** Windows 11 Pro 26200, `D:` ReFS Dev Drive (workspace and
backstore volume; 8.3 generation off), `C:` NTFS. Foreign load heavy throughout
(sibling `cargo check`/`clippy --workspace` and a platform `nextest` in other
worktrees), so this entry reasons in **spelling classification and host-file
presence, never wall-clock**.

#### 1. Which spellings leaked, and why

The escape is that a DOS device map redirects a whole drive **letter** and never
the underlying volume, so any name that reaches the volume without going through
the letter bypasses the map. The classifier's single translator
(`nt_device_path_to_dos_path` -> `map_nt_device_path_with_mappings`, the shim's
`windows/mod.rs`) already recognised the two spellings commit 47f7a9df3
registered — the plain `\Device\HarddiskVolumeN\...` and `\??\Volume{...}\...` —
but not the wrappers a caller can stack in front of them, nor the volume-GUID
form in the posture where no launcher identity is published.

| spelling (of a workspace file)                                     | net ON (default) | net OFF      | mechanism                                                     |
| ------------------------------------------------------------------ | ---------------- | ------------ | ------------------------------------------------------------- |
| `\??\Volume{...}\<ws>\x`, `\\?\Volume{...}\<ws>\x`                 | mediated (1)     | **HOST**     | GUID identity published only under net ON (47f7a9df3)         |
| `\Device\HarddiskVolumeN\<ws>\x` (root-less NT via `NtCreateFile`) | mediated (1)     | mediated (2) | device form covered both postures                             |
| `\\?\GLOBALROOT\Device\HarddiskVolumeN\<ws>\x`                     | **HOST**         | **HOST**     | `GLOBALROOT\` wrapper never peeled                            |
| `\??\GLOBALROOT\Device\HarddiskVolumeN\<ws>\x`                     | **HOST**         | **HOST**     | same                                                          |
| `\\.\Volume{...}\<ws>\x`                                           | mediated (3)     | **HOST**     | `\\.\` reaches `\??\Volume{...}` at the NT layer under net ON |

(1) via the launcher-published `AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`.
(2) via the in-process `QueryDosDeviceW("D:")` fallback (drive un-redirected under net OFF).
(3) `\\.\` is rewritten to `\??\` by `RtlDosPathNameToNtPathName_U` before the NT
hook sees it, so under net ON it rode the existing GUID mapping; the direct
`\\.\` string still reached the Win32 `CreateFileW` classifier unpeeled.

So the net-ON default leaked through the two `GLOBALROOT` spellings (a
device-namespace write), and net OFF leaked through those **plus** every
volume-GUID form (no published identity). The correction to the prior entry's
§ 5: the leaking net-ON form is the `GLOBALROOT`-wrapped **device** name, not the
bare volume-GUID name (which is already mediated under net ON) — the prior
entry's one-line attribution conflated the two.

#### 2. The fix, at the classifier's single entry

`PROVED` by unit tests. `nt_device_path_to_dos_path` is the one high-fan-in
point every classification consults (`canonicalize_for_daemon`,
`nt_should_skip_path`, `should_skip_path`, the handle-anchor resolver), so the
normalisation is applied there, once:

- **`peel_nt_volume_wrappers`** strips one outer prefix (`\??\`, `\\?\`, `\\.\`)
  and then any run of the object-manager root symlinks `GLOBALROOT\`,
  `GLOBAL??\`, `??\`, reducing every spelling above to the canonical
  `Device\HarddiskVolumeN\...` / `Volume{...}\...` core the identity table
  already matches. A device or volume name of a **different** volume still fails
  to match, so nothing outside the redirected drive is relabelled.
- **In-process GUID resolution for the net-OFF posture.**
  `interpose_dos_device_mappings`' fallback — which runs for the
  workspace/backstore drive only when no launcher identity covers it, i.e. the
  drive is un-redirected — now also registers the volume-GUID form via
  `GetVolumeNameForVolumeMountPointW` (`query_volume_guid_form`), not only the
  `\Device\...` form from `QueryDosDeviceW`. This is the § 5.8 "the hooks are the
  primary mechanism" property applied to the volume namespace: net OFF must not
  depend on the map, and now it does not.

**Why there is no adapter-side half (unlike the 8.3 fix, 0b86e605f).** The
WinFsp adapter only ever sees opens that resolved _through the branch_, i.e.
through the redirected drive letter, and it receives them as branch-relative
paths. A volume-device or volume-GUID spelling resolves _past_ the drive letter
straight to the host volume — that is the escape — so it never reaches the
adapter at all, and there is no adapter-side classification to harden. The
shim's classifier is therefore the only line against this class; the § 5.8 map
cannot be (it is keyed on the letter), which is why the fix had to hold with the
net OFF as well as ON.

#### 3. Result

`PROVED` by `e2e_windows_sandbox_interpose_volume_device_spellings_do_not_escape`
(probe `volume_spelling_escape_probe`): inside the sandbox, under **both** § 5.8
postures, it learns the workspace volume's GUID and device names from
`GetFinalPathNameByHandleW`, writes a marker under `sub/` through all six
spellings (three via `CreateFileW`, three via a direct root-less `NtCreateFile`),
and reads/writes a blacklisted file on the same volume through the volume GUID
and the `GLOBALROOT` device. Assertions: no marker on the host workspace; each
OK write visible in the sandbox's own `ls sub` (mediated into the overlay, not
dropped); the blacklisted read denied and its contents never printed; the
blacklisted host file unchanged. Against a pre-fix shim
(`AGENTHARBORFS_INTERPOSE_SHIM_PATH` = the same tree with `windows/mod.rs` at
`HEAD`, built into a scratch DLL; confirmed by content — it lacks the peeler's
`global??\` literal) the test **fails with 17 violations**; with the fix it
passes. Measured outcome per spelling (the table in § 1 is this measurement):

| spelling                                                      | pre-fix, net ON | pre-fix, net OFF | fixed, both |
| ------------------------------------------------------------- | --------------- | ---------------- | ----------- |
| `VOL_GUID` (`\\?\Volume{…}`)                                  | mediated        | **HOST**         | mediated    |
| `DOT_VOL` (`\\.\Volume{…}`)                                   | mediated        | **HOST**         | mediated    |
| `NT_QQ_VOL` (`\??\Volume{…}`, NtCreateFile)                   | mediated        | **HOST**         | mediated    |
| `GLOBALROOT_DEV` (`\\?\GLOBALROOT\Device\…`)                  | **HOST**        | **HOST**         | mediated    |
| `NT_DEV` (`\Device\…`, NtCreateFile)                          | mediated        | mediated         | mediated    |
| `NT_GLOBALROOT_DEV` (`\??\GLOBALROOT\Device\…`, NtCreateFile) | **HOST**        | **HOST**         | mediated    |

**The blacklist was bypassed too, and not only for reads.** Pre-fix, the
blacklisted file was _read_ (its contents printed in the sandbox) and
_overwritten on the host_ through `\??\GLOBALROOT\Device\…` with the net ON, and
through `\??\Volume{…}` with the net OFF — the same unclassified spellings skip
the blacklist deny exactly as they skip workspace mediation. With the fix every
blacklisted read and write through either spelling fails
`STATUS_ACCESS_DENIED` (`0xc0000022`), which the test requires specifically (a
"not found" would mean the probe never named the file).

#### 4. Regression coverage, with ablation

- `windows/mod.rs` unit tests:
  `peel_nt_volume_wrappers_reduces_every_spelling_to_the_object_core` (the peeler
  in isolation); the GLOBALROOT / `GLOBAL??` / `\\.\` / forward-slash cases added
  to `respelled_spellings_classify_back_to_their_drive_letter`, plus the negative
  cases (a different volume, GLOBALROOT-wrapped, must **not** map);
  `the_in_process_fallback_registers_the_workspace_volume_guid` (net-OFF GUID
  wiring smoke test).
- e2e `e2e_windows_sandbox_interpose_volume_device_spellings_do_not_escape`
  (above), proven to fail against the pre-fix shim.

**Suites.** Built (debug) into an isolated `CARGO_TARGET_DIR` on `C:` with the
host `cargo` 1.98.1 — another session was running `cargo check`/`clippy`/
`nextest` against the shared workspace target throughout, and a second consumer
on one target dir is a known source of phantom failures — and run through
`scripts/run-test-suite.sh` with each shim DLL pinned by
`AGENTHARBORFS_INTERPOSE_SHIM_PATH`:

- `agentharborfs-interpose-shim` + `agentharborfs-winfsp-host` unit suites
  (nextest): **316/316** (249/249 for the shim with `--all-features`).
- `sandbox_workspace_agentharborfs_windows` + `sandbox_path_classes`: **56/57**,
  0 skipped. The one failure is
  `e2e_windows_sandbox_interpose_safety_net_off_bypasses_the_adapter_entirely`'s
  **time-share** assertion (pass-through must dominate the net-ON adapter
  _nanoseconds_; measured 12–20 % over 76–274 operations). It is **not** this
  change: rerun alone three times each, it fails identically with the pre-fix
  shim (13.0 / 15.3 / 16.0 %) and the fixed one (12.0 / 17.7 / 20.5 %). Its
  operation-count half (net OFF = 0 adapter ops) passes. Most likely this
  harness (debug binaries, a CPU-saturated host) — the 56/56 of the previous
  entry was a release build; recorded, not investigated here, and the assertion
  was left as is.
- clippy (`-p agentharborfs-interpose-shim -p ah-cli --all-targets`): no
  warning in any file this change touches.

#### 5. Remaining gaps (documented in § 5.11, not fixed here)

- **A second drive letter aliasing the workspace volume**, created inside the
  sandbox with `subst` / `DefineDosDevice` (`subst W: D:\`): `W:` is a fresh
  symlink in the process's own device map that no published identity names, so
  `W:\<ws>\x` classifies as an out-of-workspace drive. The general fix keys
  classification on the resolved (volume identity, volume-relative path) of every
  drive letter, resolving unknown letters through the live device map.
- **Mount points / junctions onto the workspace volume**: a reparse point the
  kernel follows, which the lexical classifier does not — the same limit § 5.6
  already records for junctions and symlinks under the short-name rule.

Both require resolving the alias to the underlying object, which the shim avoids
on the hot path; they are lower severity because the sandboxed process must first
create the alias, or the host must pre-place the junction, whereas the volume
GUID/device is simply readable.

#### Corrections to earlier entries

- The 2026-09-25 (later) entry's § 5 ("A separate, pre-existing escape found
  beside it") is now **answered and closed** by this entry. Its one-line
  attribution of the net-ON leak to the "volume-GUID form" is corrected: under
  net ON the bare volume-GUID form was already mediated (47f7a9df3); the net-ON
  leak was the `GLOBALROOT`-wrapped device name. The volume-GUID form leaked only
  under net OFF, where no launcher identity is published.

#### Where I may be wrong

- The in-process net-OFF GUID resolution calls
  `GetVolumeNameForVolumeMountPointW` from inside a hooked process. It is issued
  once per process (in a `OnceCell` init on the first classification, not during
  `DllMain`) and does not open a file through `CreateFile`, so it should not
  re-enter the hooks; if a future change moved classification earlier, that
  assumption would need re-checking.
- Measured on the deterministic probe under both postures on this host; no whole
  build census was re-run (benchmarks out of scope). The classification unit
  tests are the exact, host-independent coverage.
- The `subst`/second-drive-letter and junction gaps are argued, not measured
  here; they are the next items if this class is pursued further.

### 2026-09-30 — Out-of-process activation brokers are gated at the client chokepoint

Follow-up to the § 5.8 architecture gate (2026-09-25). That gate refuses a
child the shim cannot inject into; it does nothing for the other half of the
§ 2.1 residue — a process a **broker** creates on the sandboxed process's
behalf. Those are the routes named in the coverage table's "documented gap"
row: COM local/proxy servers, WMI `Win32_Process.Create`, the Task Scheduler,
the SCM, and explorer-brokered `ShellExecute`. The new process is a child of
`svchost`/`WmiPrvSE`/`services`, never shimmed, never device-map-bound, so it
writes straight to the host with the § 5.8 net on and off alike.

#### 1. Probe: which routes actually work for the operator's token (this host)

A dependency-free probe (`bench/route-probe.ps1`, artifact-free: it creates then
releases COM objects and passes a deliberately-invalid WMI command so nothing
spawns) measured route _availability_ directly, recording the token. Run on
Windows 11 26200 as `eli-pc\zahary` (elevated / High integrity — noted because
elevation widens the SCM route but not the COM/WMI ones):

| route                                           | result on this host                                                                                                                                    |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `CoCreateInstance` `WbemScripting.SWbemLocator` | ACTIVATED                                                                                                                                              |
| `CoCreateInstance` `Schedule.Service`           | ACTIVATED                                                                                                                                              |
| `CoCreateInstance` `Shell.Application`          | ACTIVATED                                                                                                                                              |
| `CoCreateInstance` `ShellWindows`               | ACTIVATED (returns the running explorer's)                                                                                                             |
| `CoCreateInstance` `ShellBrowserWindow`         | ACTIVATED                                                                                                                                              |
| `CoCreateInstance` `MMC20.Application`          | ACTIVATED                                                                                                                                              |
| WMI `Win32_Process.Create('')`                  | reachable — provider returned `ReturnValue=21` (invalid-parameter, i.e. it got to the provider; a valid command would spawn under `WmiPrvSE.exe`)      |
| SCM `OpenSCManager(SC_MANAGER_CREATE_SERVICE)`  | requires elevation — denied to a standard token (service _creation_ is not a standard-user route; _starting_ an existing service can be, per its DACL) |

So every COM broker and the WMI process-create route are reachable with no
elevation; only SCM service **creation** needs admin. The resulting process in
every case is parented by the broker, i.e. unconfined — confirmed by
construction (the parent is not in the sandbox process tree the shim injects
into), not re-measured, since it is the same fact the § 5.8 device-map
process-tree analysis already established.

#### 2. The fix: refuse at the broker's client-side API, in the shimmed process

The broker request _originates_ in the sandboxed (shimmed) process through a
handful of client entry points. Those we can hook, and refusing there means no
unconfined process is ever created. Policy is shared and dependency-free in
`ah_win_image::activation_policy` (a broker-CLSID denylist + the broker-CLI
basenames, unit-tested cross-platform); the Windows FFI/hook wiring is
`crates/agentharborfs-interpose-shim/src/windows/activation_hooks.rs`, with the
`CreateProcess*` broker-launcher check in `process_hooks.rs`.

- `ole32!CoCreateInstance` / `CoCreateInstanceEx` / `CoGetClassObject` → refuse
  (`E_ACCESSDENIED`) the WMI locator (`WbemLocator` `{4590F811-…}`, scripting
  `SWbemLocator` `{76A64158-…}`), Task Scheduler (`Schedule.Service`
  `{0F87369F-…}`, legacy `CTaskScheduler` `{148BD52A-…}`), `ShellWindows`
  `{9BA05972-…}`, `ShellBrowserWindow` `{C08AFD90-…}`, `Shell.Application`
  `{13709620-…}`, `MMC20.Application` `{49B2791A-…}`, `WSMan.Automation`
  `{BCED617B-…}`.
- **Verdict is `CLSCTX`-independent** — the key correctness point. The
  WMI/Task-Scheduler/`Shell.Application` classes register an _in-process_
  proxy (`InprocServer32`) and broker the out-of-process call only afterward
  (`IWbemLocator::ConnectServer`, `ITaskService::Connect`, `ShellExecute`), so a
  `CLSCTX_LOCAL_SERVER`-bit gate would have missed exactly the WMI route the
  probe found most dangerous. Denying the CLSID for any context is safe because
  none of these classes has a legitimate in-proc use in a build sandbox.
- `ole32!CoGetObject` → refuse `winmgmts:` (WMI) and `new:` (class-by-moniker)
  monikers, the WSH/PowerShell form that reaches the same brokers without an
  explicit `CoCreateInstance`.
- `advapi32!CreateServiceW/A`, `StartServiceW/A` → refuse outright
  (`ERROR_ACCESS_DENIED`); a service reaches `services.exe`.
- `CreateProcess*` of `wmic.exe`/`schtasks.exe`/`sc.exe`/`at.exe` → refuse as
  defense-in-depth (those tools are ordinarily injected and their internal
  activation is already refused by the COM/SCM hooks; this covers a
  hypothetical injection gap). General interpreters (`powershell`, `cmd`,
  `cscript`) are deliberately NOT name-banned — they are covered by the
  client-API chokepoint when they perform an activation.

Toolchain-safe by design: MSYS2, git, gcc, cargo and node never create these
classes or services; only these specific CLSIDs/executables are touched and all
other COM (in-proc or out) passes through.

**No opt-out.** An interim revision read an `AGENTHARBORFS_INTERPOSE_BROKER_POLICY=0`
kill switch from the environment and propagated it to descendants. That was
itself an escape: the sandboxed process owns its environment, so it could set
the variable for itself before its first COM call or for any child it spawns and
switch the gate off. The shipped gate reads no environment and has no in-process
off state; a debugging opt-out, if ever needed, must come from the launcher's
trusted configuration at injection time. Pinned by
`e2e_windows_sandbox_interpose_broker_policy_cannot_be_disabled_from_inside`.

#### 3. What the client-side hook cannot close, and the mitigation

It is a user-mode hook, so anything that reaches a broker _without_ the hooked
client API defeats it: a hand-rolled DCOM/ALPC/RPC request straight to
`rpcss`/`WmiPrvSE`/the SCM, a WMI path through the MI client (`mi.dll`) over
WSMan/DCOM rather than `WbemLocator` (`Invoke-CimMethod`), or any activation
from a process that already lost the shim. The kernel-enforced answer is
**AppContainer mode** (§ 2, § 4.1, § 18): the workload token is a per-session
AppContainer SID with no grant to the host workspace, so a brokered child
inherits no write access even though it is unshimmed. A **restricted /
low-integrity token** (§ 4.2) narrows the same in interpose mode; a job object
with `JOB_OBJECT_UILIMIT_*` blocks the USER-handle/shatter/DDE vectors some
`ShellWindows` brokering uses, though a job bounds lifetime (§ 4.3) and does not
confine a process parented outside it. Recorded precisely in the spec's § 2.1
and § 5.8.

#### 4. Tests

- Policy unit tests in `ah_win_image::activation_policy`: GUID memory-layout,
  broker recognition, `CLSCTX`-independent deny incl. the in-proc case,
  non-broker allow, `winmgmts:`/`new:` moniker deny vs `WinNT:`/`LDAP:`/`clsid:`
  allow, broker-CLI basename matching vs ordinary toolchain exes.
- e2e in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, each
  against a real `agentharborfs-interpose` sandbox:
  `e2e_windows_sandbox_interpose_wmi_process_create_is_refused_not_leaked` (the
  host-write escape), `…_com_broker_activation_is_refused`,
  `…_broker_launcher_process_is_refused`, and
  `…_broker_policy_cannot_be_disabled_from_inside` (the variable set for the
  sandbox, the process itself and its child — every activation still refused).
  Non-vacuity comes from running the same probe directly on the host (no
  sandbox, no shim) first: if the route is unavailable there the test skips
  rather than passing.

#### 4b. Ablation — each test proven to fail without the fix (measured)

The four e2e tests were run against three builds of the shim, swapped into the
same `ah` build's target directory (so the only variable is the DLL): the
pre-fix shim from `origin/agents` (`9f90c7b7b`), the interim revision with the
env kill switch, and the final gate.

| shim build                 | wmi | com | launcher | override | result |
| -------------------------- | --- | --- | -------- | -------- | ------ |
| pre-fix (`origin/agents`)  | ✗   | ✗   | ✗        | ✗        | 0/4    |
| interim (env kill switch)  | ✓   | ✓   | ✓        | ✗        | 3/4    |
| final (unconditional gate) | ✓   | ✓   | ✓        | ✓        | 4/4    |

With the pre-fix shim, `Win32_Process.Create` returned `0` inside the sandbox
(a `cmd.exe` was spawned under `WmiPrvSE.exe`), all four broker classes
activated, and `sc.exe` ran. With the interim revision the override test saw
`SELF_COM_OK` and `CHILD_COM_OK` — the variable, set by the sandboxed process
for itself and for its child, switched the gate off. With the final gate the
shim logs `broker gate: REFUSED CoGetClassObject of WMI locator` (the CLR and
`System.Management` activate through `CoGetClassObject`, which is why that
entry point is hooked alongside `CoCreateInstance[Ex]`) and `sc.exe` fails with
bash exit 126. Host controls on this machine: `HOST_WMI_RV:21`, every broker
`COM_OK`.

#### 5. Where I may be wrong

- The COM denylist is a _set_, not a proof of completeness. Other DCOM lateral
  classes exist (`Excel.Application`, `Outlook.Application`, various `*.Application`
  automation objects); they are not process-launch brokers in the build-sandbox
  sense and are left out to keep the list toolchain-safe, but a hostile-code
  posture should rely on AppContainer, not the denylist.
- `Invoke-CimMethod`/MI is documented as a residual, not tested as closed. If a
  measurement shows it routes through `WbemLocator` after all it would be
  covered; the conservative claim is that it is not.
- The broker-CLI `CreateProcess` ban is defense-in-depth; if a real toolchain is
  ever found to launch `sc.exe`/`schtasks.exe` for a benign read, the ban would
  be narrowed to launch-intent (argument-aware) — never relaxed through an
  in-sandbox switch.
- Env-driven shim settings of the same shape exist outside this change and were
  NOT fixed here: `AGENTHARBORFS_INTERPOSE_BLACKLIST`/`_CARVEOUT`/`_OVERLAY` and
  `AGENTHARBORFS_DEVICE_MAP_DIRECTORY` are read by each child's shim from its
  environment, and `process_hooks::build_propagated_env_block` propagates the
  _parent process's own_ values — which a native sandboxed process can rewrite
  with `SetEnvironmentVariableW` before spawning. By code reading, that lets a
  sandboxed process clear the blacklist or widen the writable carve-outs for its
  children. Not measured here; it needs the same treatment (launcher-owned
  payload, not environment).

### 2026-09-30 — The two remaining § 5.11 aliasing gaps are closed: a second drive letter, and junctions onto the workspace volume

**Goal.** Close the two aliasing mechanisms the 2026-09-25 (later still) entry
left documented in § 5.11 as "remaining gaps": (1) a **second drive letter that
aliases the workspace volume**, created inside the sandbox with
`subst` / `DefineDosDevice` / `NtCreateSymbolicLinkObject`, and (2) **junctions /
mount points / directory symlinks onto the workspace volume**, created inside the
sandbox with `FSCTL_SET_REPARSE_POINT` / `CreateSymbolicLinkW` (`mklink /J|/D`).
Both are § 5.2 / § 5.11 classification gaps: the § 5.8 device map redirects only
the workspace's drive **letter**, and the lexical classifier resolves neither a
second letter aliasing the same volume nor a reparse point the kernel follows.

**Machine state.** Windows 11 Pro 26200, `D:` ReFS Dev Drive (workspace and
backstore volume), `C:` NTFS. This entry reasons in **spelling classification
and host-file presence**, not wall-clock (aliasing is a correctness property,
not a cost one; the classifier de-alias touches only non-workspace drive letters
and caches per letter, so the hot path — everything on the workspace drive —
pays nothing).

#### 1. The escape, and why the drive-letter map does not cover it

`subst X: D:\ws` (which calls `DefineDosDeviceW`) creates a symlink `X:` in the
calling process's DOS device map — inside the sandbox, the shared § 5.8 private
map. `X:` is a letter the launcher never redirected and no published identity
names, so `X:\<ws-relative>\file` classified as an out-of-workspace drive
(read-only passthrough). Under the net-OFF posture the passthrough reached the
**host** workspace, and a blacklisted file spelled through the alias skipped the
blacklist deny. A junction planted at a writable carve-out
(`FSCTL_SET_REPARSE_POINT`) or a directory symlink (`CreateSymbolicLinkW`)
pointing into the workspace / a blacklisted directory is the same class through a
reparse point the kernel follows and the lexical classifier does not.

The sandboxed process must first _create_ the alias — creating a reparse point
needs a writable link location, which outside the workspace is only a
`--mount-rw` carve-out — so this is a lower-severity class than the volume-GUID
spelling (which was simply readable). But it is reachable, so it is closed.

#### 2. The fix — refuse to create, resolve if it exists

> **Superseded (2026-10-03).** The two _refuse_ bullets below no longer
> describe the sandbox: Windows-Sandbox-Transparency M3 and M5 replaced them
> with virtualization (§ 1.2) — a link in a carve-out is created on the host
> and resolved by the classifier, and a drive-letter alias is a session-owned
> entry in the private device map. The _resolve_ bullets stand. See the
> 2026-10-03 entries below.

Real developer tooling never creates a boundary-crossing alias: MSYS2/Cygwin,
gcc/MinGW, git and cargo build with ordinary files, directories and (rarely)
in-tree symlinks; none run `subst`, call `DefineDosDevice`, create
object-manager symlinks, or set reparse points from outside the workspace into
it. So the § 5.11 "refuse vs. resolve" decision is **refuse** for creation, with
classifier resolution as defence in depth (and the primary line for a host-placed
alias visible through the object-manager `\GLOBAL??` fallback).

- **Drive-letter alias — refuse:** the `DefineDosDeviceW` / `DefineDosDeviceA`
  hooks refuse any drive-letter (re)definition or removal (covers `subst.exe`, a
  same-architecture child the shim injects into), and the
  `NtCreateSymbolicLinkObject` hook refuses a drive-letter object name.
- **Drive-letter alias — resolve:** `canonicalize_for_daemon` keys on the
  resolved (volume identity, volume-relative path) of every drive letter.
  `dealias_drive_letter_path` resolves an unknown letter through the live device
  map with `QueryDosDeviceW` (a map read, no file open — safe on the hot path,
  unlike `GetFinalPathNameByHandleW`), maps a `subst` target (`\??\D:\ws`) or a
  raw device / volume-GUID target back onto its real drive letter, follows a
  bounded alias chain, and leaves an unrelated alias untouched. Own
  (workspace/backstore) letters are skipped; results are cached per letter.
- **Reparse point — refuse:** the `CreateSymbolicLinkW` hook and the
  `NtFsControlFile` hook (`FSCTL_SET_REPARSE_POINT`) refuse planting a reparse
  point at an out-of-workspace location whose target resolves into the workspace
  or a blacklisted directory (`reparse_creation_escapes`,
  `reparse_substitute_name`, `link_target_absolute`).
- **Reparse point — resolve (defence in depth, both layers, per § 5.6 / commit
  `0b86e605f`):** `FsCore::classify_path` (which already canonicalised a symlink
  target for the blacklist in interpose mode) now also reclassifies a resolved
  target into the **workspace**; and the WinFsp adapter's `classify_for_branch`
  resolves reparse points (`resolve_reparse_target`) before its own § 5.2
  enforcement, for the lexically-outside classes that could hide one.

#### 3. Why there is no adapter-side half for the drive-letter alias

A second drive letter aliases the volume in the **process's device map**, which
only the shim (running in the process) can read; the adapter serves opens that
already resolved through the branch, so it never sees the alias. The classifier
is therefore the only place to catch it — exactly as the volume-namespace fix
(47f7a9df3 / the 2026-09-25 entries) had no adapter half. The reparse class, by
contrast, reaches the volume as a real host path, so it does have an adapter
half.

#### 4. Regression coverage

- Unit tests (`crates/agentharborfs-interpose-shim/src/windows/mod.rs`):
  `dealias_maps_a_subst_drive_onto_the_workspace_letter`,
  `dealias_follows_a_namespaced_alias_spelling`,
  `dealias_leaves_the_own_workspace_drive_untouched`,
  `dealias_leaves_an_unrelated_alias_alone`,
  `dealias_follows_a_bounded_chain_without_looping`,
  `drive_letter_device_names_are_recognised`,
  `link_target_absolute_joins_relative_targets_and_keeps_absolute_ones`,
  `reparse_substitute_name_parses_mount_point_and_symlink_buffers`.
- Unit, defence in depth (each with an ablation — the fix disabled, the test
  fails on its first assertion; restored, it passes):
  `junctions_into_blacklist_or_workspace_are_reclassified_without_the_shim`
  (WinFsp adapter, `crates/agentharborfs-winfsp-host/src/main.rs`) and
  `interpose_junction_is_classified_by_its_resolved_target_on_windows`
  (`FsCore::classify_path`, `crates/agentharborfs-core/src/vfs.rs`). Both build
  real `mklink /J` junctions (no privilege needed). The core ablation also
  exposed a **pre-existing** Windows defect: the interpose "blacklist covers
  symlink targets" realpath check compared `std::fs::canonicalize`'s `\\?\`
  verbatim path against plain-spelled policy roots and therefore never matched
  on Windows (its existing test is `#[cfg(unix)]`). `strip_verbatim_prefix`
  fixes that.
- End-to-end
  `e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape`
  (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe
  `drive_alias_escape_probe`): under **both** § 5.8 postures, from inside the
  sandbox, a `DefineDosDeviceW` drive alias onto the workspace and onto a
  blacklisted directory, and a junction and a directory symlink from a
  `--mount-rw` carve-out into the workspace and a blacklisted directory, each
  then written / read through; plus a **control** junction that stays inside
  the carve-out and must still be creatable (so the refusals are specific, and
  the carve-out genuinely accepts reparse points). Asserts no marker on the host
  workspace, the blacklisted contents never printed, the host blacklist file
  unchanged.

  **Safety of the probe itself.** Unhooked, `DefineDosDeviceW` is serviced by
  CSRSS in the caller's _logon-session_ DOS device map — outside the sandbox's
  private map, visible host-wide. So the probe first resolves the shim's
  exported `agentharborfs_alias_guard_version` marker and issues
  `DefineDosDeviceW` **only** under a shim that will intercept it; under a shim
  without the marker it skips those cells and the test records a violation
  ("the injected shim does not confine drive-letter alias creation"). No alias
  is ever created outside the private map, in either run.

  **Measured, fixed shim** (injected DLL confirmed from the sandbox log): every
  boundary-crossing creation refused `ERROR_ACCESS_DENIED` (5) in both
  postures; the control junction created with the net OFF. **PASS.**

  **Measured, pre-fix shim** (`AGENTHARBORFS_INTERPOSE_SHIM_PATH` = the shim
  built from `origin/agents` sources; injected DLL confirmed from the sandbox
  log, and by content — it lacks the guard marker): **FAIL, 7 violations.**

  | case (pre-fix shim)               | net OFF              | net ON              |
  | --------------------------------- | -------------------- | ------------------- |
  | alias guard                       | absent (violation)   | absent (violation)  |
  | junction carve-out → workspace    | created; write HOST  | `ERR:1` (see below) |
  | junction carve-out → blacklist    | created; secret read | `ERR:1`             |
  | dir symlink carve-out → workspace | created; write HOST  | created; write HOST |

  With the net ON a `--mount-rw` drive is itself § 5.8-redirected into the
  WinFsp branch, which does not implement `FSCTL_SET_REPARSE_POINT`, so a
  junction cannot be created there at all (`ERROR_INVALID_FUNCTION`) — the
  junction vector is live only with the net OFF; the test accepts `ERR:1` for
  the control junction in that posture and nothing else. The **directory
  symlink** escaped in **both** postures pre-fix.

**Suites.** Debug build in an isolated `CARGO_TARGET_DIR`, shim pinned by
`AGENTHARBORFS_INTERPOSE_SHIM_PATH` and verified by content (the guard marker)
before each run: `agentharborfs-interpose-shim` unit suite **257/257**; the
whole `sandbox_workspace_agentharborfs_windows` e2e suite **52/52**; clippy
`-D warnings` clean on the four touched crates. An earlier suite run reported
this test failing with 7 violations — that run had silently injected the
**pre-fix** DLL (a build aborted on a locked `agentharborfs-winfsp-host.exe`
left running by a previous e2e, and the stale ablation DLL was copied in its
place), i.e. an unplanned second pre-fix confirmation; hence the content check.

**Pre-existing breakage repaired in passing.** `af473ca23` retired the
`ah agent sandbox` spelling for `ah sandbox`, but three tests in
`sandbox_workspace_agentharborfs_windows.rs` still invoked the old one and so
failed immediately on `agents` (`unrecognized subcommand 'sandbox'`) — including
`e2e_windows_sandbox_interpose_volume_device_spellings_do_not_escape` and
`e2e_windows_sandbox_interpose_short_name_spellings_classify_like_long_ones`.
They now use `ah sandbox` and pass.

Docs: § 5.11 "Remaining gaps" replaced with the two "closed 2026-09-30"
subsections.

#### Where I may be wrong

- `dealias_drive_letter_path` caches `QueryDosDeviceW` per letter (including
  negatives, to keep the common `C:` path cheap). That is only sound because
  in-sandbox alias _creation_ is refused, so the device map is stable for the
  process lifetime after start; a host-placed alias present at start is stable
  too. If a future change allowed in-sandbox alias creation, the cache would
  need to drop the negative entries. (It did: M5, 2026-10-03, made every
  cached answer valid for one generation of the session's alias broker.)
- The reparse defence in the daemon / adapter calls `std::fs::canonicalize`,
  which follows every reparse point and resolves case. It is confined to the
  lexically-outside classes and reclassifies only into a stricter class, so a
  non-reparse outside path (canonicalised only in case/prefix) is a no-op — but
  the extra host stat is real, and is the reason the shim refuse-on-create is
  the first line and the resolution is defence in depth. (Since M3 the shim's
  first line is its own resolution of carve-out links, `resolve_carveout_links`,
  not a refusal.)
- Measured on the deterministic probe under both postures on this host; the
  classification unit tests are the exact, host-independent coverage.

### 2026-10-03 — Carve-out links are resolved instead of refused (Windows-Sandbox-Transparency M3)

The 2026-09-30 entry above refused creating a junction or directory symlink at
an out-of-workspace location whose target was in the workspace or the
blacklist (`reparse_creation_escapes`). Milestone M3 of
`milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` removed
that refusal (§ 1.2: a link in a writable carve-out is "created on the host …
with every access through it classified by its resolved target") and replaced
it with resolution in the shim's classifier, `resolve_carveout_links`:

- **What it costs.** Nothing for a path outside every carve-out root (one
  lexical prefix test against the roots, already done for `is_carveout`). For
  a path inside one, one `GetFileAttributesW` per component below the root,
  plus one `FSCTL_GET_REPARSE_POINT` per link found, on the path's host
  spelling — a redirected drive is read through its § 5.10 volume-GUID name,
  so the queries never go through the WinFsp adapter. Not measured as a
  benchmark: carve-outs are not on the bench-nim path.
- **Why the refusal was not enough.** Measured on the pre-M3 tree with the
  § 5.8 map off: a junction from a carve-out onto a _read-only passthrough_
  directory (neither workspace nor blacklist, so not refused) let a write land
  in that host directory. And with the refusal simply removed, a directory
  symlink the WinFsp adapter created on the host (map on) wrote through to the
  host workspace until the classifier read host links past the map.
- **Also found.** The daemon resolves the targets of links stored in the
  branch (M2) but was never given the session's blacklist or carve-outs, so a
  link in the workspace read a blacklisted file from the host on all three
  configurations; the launcher now passes `--blacklist-path` /
  `--carveout-path`. See § 5.11 of `Local-Sandboxing-on-Windows.md`.

### 2026-10-03 — Reparse points on the WinFsp volume (Windows-Sandbox-Transparency M4)

The adapter's volume is now mounted with `ReparsePoints` and implements
WinFsp's reparse-point callbacks, so a link in a carve-out the § 5.8 map
redirects is created on the host, reported and listed as NTFS does it (until
now: junctions `ERROR_INVALID_FUNCTION`, symbolic links unreadable as links),
and every access through a link on the volume is resolved by WinFsp and comes
back under the target's name. See § 5.11 "Links on the WinFsp volume".

- **What it costs on the passthrough path.** `GetSecurityByName` must answer
  `STATUS_REPARSE` for a path through a link, so every passthrough lookup now
  checks its parent: one `std::fs::canonicalize` of the parent (an open, a
  final-path query, a close — constant in the path's depth), and only when it
  does not reproduce the lexical spelling (a link, an 8.3 or non-ASCII case
  spelling, a missing parent) a walk of one attribute query per component.
  Reporting a link costs one more open + `FileAttributeTagInfo` query, only
  for an object that has `FILE_ATTRIBUTE_REPARSE_POINT`. Not benchmarked here:
  the bench-nim toolchain path has no links, so it pays the single
  `canonicalize` per lookup; a bench-nim re-measure under the WinFsp
  transport is the check to run if this shows up.
- **What stays hidden.** Only `IO_REPARSE_TAG_SYMLINK` and
  `IO_REPARSE_TAG_MOUNT_POINT` are reported. WOF-compressed system files,
  cloud-files placeholders, dedup and app-exec links need a file-system filter
  on the host volume, which the I/O manager cannot reach through a WinFsp
  reparse; they keep being read through the host as before.

### 2026-10-03 — Drive-letter aliases are session-owned instead of refused (Windows-Sandbox-Transparency M5)

`subst`, `DefineDosDevice` and a drive-letter `NtCreateSymbolicLinkObject`
inside the sandbox used to fail `ERROR_ACCESS_DENIED` (the interim refusal of
2026-09-30, above). With the § 5.8 map on they now define an entry in the
session's private device map, owned by an alias broker the launcher runs
beside the map until the job drains; with the map off they are still refused
(§ 2.1). See § 5.8 "Drive-letter aliases defined in the session".

- **What it costs.** Nothing on any path that does not involve a drive
  letter other than the session's own: a defined alias is one pipe round trip
  to the launcher per `DefineDosDevice`. The classifier's per-letter
  `QueryDosDeviceW` cache used to be valid for the life of a process; it is
  now valid for one generation of the broker, read from a shared section (one
  atomic load per classification of a path on a foreign letter), so after an
  alias changes every process re-asks once per letter. Not benchmarked: the
  bench-nim toolchain path defines no aliases.
- **Found on the way.** A session whose `--mount-rw` or `--blacklist` root is
  on a second drive cannot start any process (`STATUS_DLL_NOT_FOUND`), and
  `QueryDosDevice` inside the sandbox names the branch for a redirected drive;
  both filed under `issues/`.

### 2026-10-03 — No boundary operation is refused where § 1.2 asks for virtualization (Windows-Sandbox-Transparency M6)

M2–M5 replaced every refuse-on-create decision of the 2026-09-30 entry: a link
in the workspace is a link node in the branch, a link in a writable carve-out
is created on the host and resolved by the classifier (both transports, both
§ 5.8 postures), and a drive-letter alias is a session-owned entry in the
private device map. `Local-Sandboxing-on-Windows.md` § 1.2 and § 5.11 now
describe that as the behaviour, not as a change from an interim one. What is
still refused is listed in § 1.2 and § 2.1: children the shim cannot load into,
processes a broker starts, and a drive-letter alias with the safety net off
(plus, inside § 5.8, aliases of the session's own and redirected letters and
targets the map cannot express).

- **Regression gate.** On `agents` @ `7382dd871`: the whole
  `sandbox_workspace_agentharborfs_windows` e2e file 64/64 (interpose with the
  map on and off, and WinFsp; no skips), and the unit suites of the crates the
  initiative touched — `agentharborfs-core` 277, `agentharborfs-interpose-shim`
  275, `ah-sandbox-windows` 106, `agentharborfs-winfsp-host` 76,
  `agentharborfs-proto` 32, `agentharborfs-daemon` 25, `ah-win-device-map` 16
  — all passing.
- **Not measured.** No cost was re-measured for M6; it changes no code. The
  per-change costs are in the M3–M5 entries above.

### 2026-10-03 — A session whose roots span two drives starts: every redirected drive is served as itself

A session whose workspace is on one drive and whose `--mount-rw` or
`--blacklist` root is on another could not start any process — not even
`cmd.exe` — on either transport: the first process died in the loader with
`STATUS_DLL_NOT_FOUND` (`0xC0000135`). Found by the M5 entry above; confirmed on
`agents` @ `b74688ae9` in all five two-drive rows of the issue, the
single-drive row running.

- **Cause.** The § 5.8 map redirects every drive a policy root is on, so the
  adapter enforces those roots for every bound process. `build_winfsp_overlay_device_map`
  pointed all of them at the branch root, `<mount>\branches\<id>`. The branch
  root is shaped like the **workspace's** drive — off the workspace prefix,
  the WinFsp host passes a path through to the root of the drive the branch's
  workspace is on (`branch_drive_root`). The launcher's log for the
  `D:`-workspace, `C:`-carve-out row named both `D:` and `C:` → the same
  `…\branches\02d82b4200000000`, so the child's `C:\Windows\System32\<dll>`
  was looked up as `D:\Windows\System32\<dll>`. A branch has one drive
  shape; the map needs a target per drive.
- **Fix.** Each drive other than the workspace's is pointed at the branch's
  view of that drive, `<mount>\branches\<id>@<L>`. The WinFsp host resolves a
  path under it as passthrough on `<L>:` itself (`PassthroughDrive::Other`),
  through the same classification as passthrough on the workspace's drive —
  carve-out writable, blacklist denied, the rest read-only. `@` cannot occur
  in a branch id; a view of the workspace's own drive, or of a branch that does
  not exist, resolves to nothing (the former would serve the host workspace
  past the overlay). `Local-Sandboxing-on-Windows.md` § 5.8 "Every redirected
  drive is served as itself"; `AgentHarborFS-Per-process-FS-mounts.md`
  § "Drive-Shaped Branch Layout".
- **Proof.** `e2e_windows_sandbox_roots_on_two_drives_run_like_one` runs the
  issue's rows — workspace on `D:` with the roots on `C:` (interpose with the
  map on, and WinFsp), workspace on `C:` with the roots on `D:`, and
  `--blacklist` alone with `cmd.exe` as the top-level program — and checks
  each class on the second drive. With the launcher's map reverted to the
  single target (everything else unchanged) every two-drive session of both
  tests — six — exits `-1073741515`, while the M5 test's one-drive layouts
  still pass; with the fix all pass.
  `e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system_across_two_drives`
  runs the M5 alias test with the alias targets on a second drive, on both
  transports, which could not run before. It is a separate test rather than
  two more sessions of the M5 one: with four sessions that test overran the
  suite's 360 s per-test budget in a full, loaded run (each session took
  81–113 s there; ~30 s unloaded).
- **What it costs.** Nothing on a single-drive session: the map, the host's
  resolution of `\branches\<id>\…` and the classification are unchanged. On a
  two-drive session the extra drive is served through the adapter exactly as
  the workspace's drive already was — before the fix it was not served at all.
  Measured in passing (one unloaded run, not a benchmark): the M5 alias
  script's WinFsp session took ~58 s with its roots on `C:` against ~30 s with
  them on the workspace's drive, the interpose session ~29 s against ~30 s.
  Where the WinFsp session's extra time goes was not measured.
  The § 5.10 respelling, where enabled, already used the pre-redirect volume
  identity the launcher publishes for every redirected drive. Not
  benchmarked: no bench workload has roots on a second drive.

### 2026-10-04 — A redirected drive letter reports the volume it names on the host

Inside a session with the § 5.8 map, `QueryDosDevice("C:")` answered the
branch directory (`\Device\HarddiskVolume5\…\agentharborfs\branches\<id>@C`)
where the host answers `\Device\HarddiskVolume5`. Confirmed on `agents` @
`c4deeab04` for both letters of a two-drive session, on the interpose
transport (map on) and the WinFsp transport, with a new probe battery
(`drive_alias_probe volume`) that asks every API reporting what a letter is.
It found three more answers with the same cause — the letter's link names a
directory on the WinFsp volume: `NtQuerySymbolicLinkObject` on `\??\C:` (the
layer under `QueryDosDevice`), `GetVolumeNameForVolumeMountPointW("C:\")`
(`ERROR_INVALID_FUNCTION` instead of `\\?\Volume{…}\`) and
`GetVolumePathNameW("C:\Users\…")` (`C:\Users\` instead of `C:\`). The
letter's entries in `QueryDosDevice(NULL)`, `GetLogicalDrives` and
`GetDriveTypeW` already matched the host.

- **Fix.** The shim answers from the host's own records, which the launcher
  already publishes for the `GetFinalPathNameByHandleW` volume forms
  (`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`): an `NtQuerySymbolicLinkObject`
  hook replaces the answer for the launcher's redirect links — identified by
  the object's name, a letter in the session's private directory with a
  published identity — with the pre-redirect NT device name, under the object
  manager's length rules; `GetVolumeNameForVolumeMountPointW` answers a
  redirected root with its published volume GUID path; `GetVolumePathNameW`
  answers a path on a redirected letter with the longest system-wide mount
  point above it (mount manager enumeration, which does not go through the
  device map). Session aliases (M5) are other links and keep their answers.
  The shim's own reads of the live map — the T8 fallback gate must see the
  redirect target — go through one guarded helper, `live_query_dos_device`,
  which replaced three copies of the same `QueryDosDeviceW` wrapper.
  `Local-Sandboxing-on-Windows.md` § 5.8 "What a redirected drive letter
  reports".
- **Proof.** `e2e_windows_sandbox_redirected_drives_report_their_host_volume`
  compares the battery's answers on the host and in the sandbox for every
  redirected drive, buffer-too-small failures included, on both transports.
  On the pre-fix shim it fails on the four rows above for both letters and
  both transports; with the fix all match. The M5 alias tests (both), the T8
  fallback test, the `GetFinalPathNameByHandleW`, volume-spelling, backstore
  name, alias-and-junction, two-drive and escape-census tests pass with the
  fix.
- **What it costs.** One `NtQueryObject` per `NtQuerySymbolicLinkObject` in a
  session with a redirect, and one mount-manager enumeration per
  `GetVolumePathNameW` of a path on a redirected letter; neither is on a file
  I/O path, and the classifier's own letter lookups are unchanged. Not
  benchmarked.
- **Not fixed here.** `GetVolumeInformationW` and `GetDiskFreeSpaceExW` on a
  redirected root describe the WinFsp volume (`AgentHarborFS`, one serial for
  every drive, a fixed 1 GiB size); the adapter answers those, so it is a
  different defect, filed under `issues/`.

### 2026-10-05 — A redirected drive reports its host volume's information, sizes and the features that work

Confirmed on `agents` @ `7d347a313` with the `drive_alias_probe volume`
battery extended to everything a volume says about itself
(`GetVolumeInformationW`, `GetVolumeInformationByHandleW`,
`GetDiskFreeSpaceW`, `GetDiskFreeSpaceExW`, and `NtQueryVolumeInformationFile`
for the volume, size, device, attribute, full-size, sector-size and extended
full-size classes on the root and on a directory, with short buffers), run on
the host and in `ah sandbox`; workspace on `D:` (ReFS Dev Drive), carve-out,
read-only and blacklist roots on `C:` (NTFS). The two transports answered
identically:

- Every path the WinFsp volume serves (drive roots, carve-out, read-only
  directory) answered as the AgentHarborFS volume: `AgentHarborFS`, label
  `AgentHarborFS`, serial `0xa11f5001` for both drives, flags `0x00040086`,
  1 × 4096-byte sectors, a 1 073 741 824-byte disk with all of it free, device
  characteristics `0x20` (host `0x20020`), no `FileFsFullSizeInformationEx`,
  and short-buffer failures shaped by the 13-character name
  (`ERROR_MORE_DATA` where the host fails `ERROR_BAD_LENGTH`).
- A **workspace** object is forwarded on both transports — in the WinFsp
  transport too, the shim hands workspace opens to the interpose daemon — to a
  handle on the backstore (`D:\AgentHarbor\agentharborfs-backstores\…`), so a
  handle on it answered as the backstore's ReFS volume, every ReFS flag
  included (`0x5fc636cf`: block refcounting, integrity streams, hard links,
  open by file ID, …). One drive, two answers depending on the path asked
  about.

A new `drive_alias_probe features` battery tries the feature behind each
`FILE_*` flag. In the workspace (forwarded handles on the ReFS backstore):
case-preserved and Unicode names, ACLs, named streams, hard links, extended
attributes and POSIX unlink work; open by file ID fails; a sparse flag is set
but never reported; a junction set on a handle could not be read back through
the same handle (`ERROR_NOT_A_REPARSE_POINT`). In the carve-out (WinFsp
passthrough to NTFS): only case-preserved and Unicode names and reparse points
work; named streams (`ERROR_INVALID_FUNCTION`), ACLs and hard links
(`ERROR_NOT_SUPPORTED`), extended attributes
(`STATUS_INVALID_DEVICE_REQUEST`), POSIX unlink and open by file ID
(`ERROR_INVALID_PARAMETER`), sparse files, object IDs and compression
(`ERROR_INVALID_FUNCTION`) fail. So the WinFsp volume advertised named
streams, which fail, and a workspace handle advertised everything ReFS has.

- **Fix.** The shim answers `NtQueryVolumeInformationFile` — the layer under
  every API above — for a handle on a redirected drive from the drive's host
  volume (its root opened by the launcher-published NT device name). It finds
  the drive from the handle map for a forwarded handle, else from the handle's
  object name: the letter whose branch view (`\branches\<id>[@<L>]`, from the
  letter's live link target) the name passes through, else the letter whose
  host volume it is on. A first version opened each view to learn its full
  object name; the escape census caught those opens as unclassified adapter
  operations, so the view is now recognized by its last components, without
  asking any file system. Identity, geometry and total size are the host's; the feature flags
  are the host's restricted to the set implemented on both transports for
  branch and passthrough objects alike — case-preserved names, Unicode names,
  reparse points (`agentharborfs_proto::volume_features`) — and
  `SupportsObjects` is `FALSE`; free space is the smaller of the host
  volume's and the overlay store's, which is what the serving volume answers
  for the handle (the adapter now reports its backstore's volume instead of a
  fixed 1 GiB; a forwarded handle is on the backstore). The junction gap is
  fixed in the shim: a successful `FSCTL_SET_REPARSE_POINT` on a workspace
  handle records the link on the handle, as the delete path already cleared
  it. The per-flag decisions are tabulated in `Local-Sandboxing-on-Windows.md`
  § 5.8 "What a redirected drive letter reports".
- **Free space, the choice.** A write through a redirected letter lands on
  that volume (carve-out) or in the store (everything the branch captures);
  the caller cannot say which, so the answer never promises more than either
  has. With the store on `D:`, `D:` reports its own free space and `C:`
  reports `D:`'s (215 GB rather than 271 GB). It is the host's exact answer
  whenever the store shares the drive's volume.
- **Proof.** `e2e_windows_sandbox_redirected_drives_report_their_host_volume`
  now compares every volume key by kind (identity exactly, flags against the
  host's restricted to the supported set, free space no more than the
  host's), on a workspace, a carve-out and a read-only directory, on both
  transports, and requires every feature the sandbox advertises to work in
  the workspace and the carve-out (and, on the host, every feature the host
  advertises — the probe's own check). On the pre-fix shim and adapter it
  fails with 180 violations (the identity, size and flag rows above for both
  drives and transports, plus named streams and the same-handle junction as
  advertised-but-failing); with the fix it passes. Unit tests:
  `agentharborfs_proto::volume_features::tests` (flag restriction, buffer
  patching, clamping in allocation units), the shim's `volume_info::tests`
  (drive from an object name, by whole components and longest prefix), the
  adapter's `volume_space_tests`.
- **What it costs.** One `NtQueryObject` per volume query on a handle the
  shim did not forward, plus a cached copy for the identity classes and a
  live host query for the size classes. Not benchmarked.
- **Not changed.** The adapter's own answer outside the hook (at the mount
  point, or for code that bypasses the shim) is still the AgentHarborFS
  volume's identity and `VolumeParams` flags, with named streams on because
  WinFsp ties name parsing to that bit. The adapter reports file index 0 for
  every object, which is why open by file ID cannot work; that is a separate
  gap, filed as
  issue `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object`, fixed in `9f1dbaff95`.

### 2026-10-05 — Every object a redirected drive serves has its own file identity

- **Measured.** A new probe, `drive_alias_probe identity`, reads for each
  object the parent listing's `FileId`, `GetFileInformationByHandle`
  (serial, index), `FileIdInfo` and `FileInternalInformation`, on the host
  and in the sandbox. On 838b6c5ef, on both transports (interpose with the
  map on, WinFsp), every carve-out and read-only-passthrough object — on the
  ReFS workspace drive and on an NTFS second drive — reported index 0 in all
  three 64-bit forms: two different files were the same file (host serial,
  0). `FileIdInfo` fails `ERROR_INVALID_PARAMETER` on the WinFsp volume,
  even outside the sandbox: WinFsp does not implement `FileIdInformation`.
  The workspace was not affected: its objects are forwarded handles on the
  backstore on both transports (every open copies up), and report the
  copies' indexes. 252 violations in all
  (`e2e_windows_sandbox_file_identity_is_the_objects`).
- **The rule.** A passthrough object reports the host's index (and its own
  four times, which were the modification time four times); the adapter now
  reads a host object from one handle (`NtQueryInformationFile(FileAllInformation)`
  in `agentharborfs_core::win_host_object`, replacing
  `std::fs::symlink_metadata`, whose index accessor is unstable) and lists a
  host directory from one handle with `FileIdBothDirectoryInformation`,
  whose `EaSize` carries a link's tag — a listing no longer opens each link
  for its tag. A branch object the adapter serves reports
  `FsCore::object_identity_in_branch`: an unchanged lower object's host
  index, pinned on the node its copy-up makes (so the identity survives the
  copy-up every open performs) unless the lower object has other names;
  otherwise its node id with bit 47 set and the top 16 bits zero, a range
  measured unused by both host file systems here (ReFS indexes carry
  `0x6000…`/`0x3000…` in the top bits, NTFS a non-zero sequence number).
- **Proof.** The e2e test passes with the fix; it requires every passthrough
  identity to be the host's, and in the workspace distinct objects distinct
  (a hard-link name written in the sandbox included), a branch junction to
  reach its target's identity, identities to survive writes and never to
  equal a passthrough object's. The adapter's `file_identity_tests` fail
  with the three index assignments reverted; `FsCore`'s
  `tests/windows_identity.rs` fail with copy-up pinning removed (2 of 4) and
  with pinning made unconditional (the hard-link test).
- **Found on the way, filed.** Workspace listings report `FileId` 0 (the
  shim synthesizes them from the daemon's entries); a junction already in
  the workspace is not followed in the branch, so the file behind it is
  copied up twice and diverges; replacing a file the adapter serves
  (`CREATE_ALWAYS`, `cmd`'s `>`) fails with "Incorrect function" — no
  `Overwrite` callback. Open by file ID stays unadvertised: WinFsp has no
  open-by-ID path, so correct indexes do not make it work.

### 2026-10-05 — Replacing a file the WinFsp adapter serves works as on the host

- **Measured.** A new probe, `drive_alias_probe replace`, replaces an
  existing file with `CreateFileW(CREATE_ALWAYS)`, `TRUNCATE_EXISTING` and
  `NtCreateFile(FILE_SUPERSEDE)` (plain files, files with attributes to merge
  or replace, a hidden file with and without `FILE_ATTRIBUTE_HIDDEN` named),
  writes into it and reads back the content, the attributes and whether it
  is still the same file; the test also runs `cmd /c "echo CMD> f"`. On
  9f1dbaff9, on both transports, in a `--mount-rw` carve-out
  `CREATE_ALWAYS` and `cmd`'s `>` failed `ERROR_INVALID_FUNCTION`
  ("Incorrect function.") and `FILE_SUPERSEDE` `STATUS_INVALID_DEVICE_REQUEST`,
  leaving every file unchanged; `TRUNCATE_EXISTING` worked. The read-only
  directory denied every replacement, as it must; the workspace (forwarded
  handles, never the adapter) replaced its files.
- **Cause.** WinFsp serves an overwriting open of an existing file as `Open`
  followed by `Overwrite`, and the adapter implemented no `Overwrite`: the
  `winfsp` crate registers `OverwriteEx`, whose default answers
  `STATUS_INVALID_DEVICE_REQUEST`.
- **The rule.** `Overwrite` empties the object in place (its identity is
  kept) and is refused wherever a write is (read-only passthrough,
  blacklisted). A carve-out file is truncated on the host through a handle
  reopened with write access — a `FILE_SUPERSEDE` open is granted `DELETE`,
  not `FILE_WRITE_DATA` — and gets `FileAttributes` (supersede) or its own
  attributes or-ed with them (overwrite), plus `FILE_ATTRIBUTE_ARCHIVE`; a
  hidden or system file is refused unless the open names those attributes,
  as NTFS refuses it. A branch object is truncated in the branch's upper
  layer; it stores no Windows attributes.
- **Proof.** `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`
  failed on 9f1dbaff9 (the carve-out rows above, on both transports) and
  passes with the fix: the carve-out answers what the host answers
  (`ERROR_ALREADY_EXISTS`, `FILE_SUPERSEDED`, the hidden-file refusal, the
  content, the same file) and its host files end with the host's
  attributes. The adapter's `overwrite_tests` fail with `Overwrite` answering
  as the default did (4 of 5) and with the hidden/system refusal removed
  (1 of 5).
- **Found on the way, filed.** What a sandboxed program reads back as a
  file's attributes is its class's, not the object's (passthrough `0x20`,
  workspace `0x80`), so a workspace hidden file is replaced where the host
  refuses; and a workspace replacement reports `GetLastError() = 0` instead
  of `ERROR_ALREADY_EXISTS` and `FILE_OPENED` instead of `FILE_SUPERSEDED`
  (issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`,
  issue `2026-10-05-replacing-a-workspace-file-reports-a-new-file`, fixed in `ec3e088bb3`).

### 2026-10-05 — A workspace object reports the overlay's identity, in a listing and on a handle

- **Measured.** With `drive_alias_probe identity` extended by `_LISTED128`
  (the 128-bit `FileId` of `FileIdExtdDirectoryInformation`) and a file the
  session creates, on 9f1dbaff9, both transports: every entry of a workspace
  listing reported `FileId` 0; `FileIdExtdDirectoryInformation` failed
  `ERROR_INVALID_PARAMETER` (the shim answered `STATUS_INVALID_INFO_CLASS`);
  and an open reported its backstore copy's identity — an unmodified file
  `6000000003b6180a` where the host file is `6000000002b617fc`, `FileIdInfo`
  the copy's ReFS identifier, a file created in the branch a backstore index
  indistinguishable from a host object's. 128 violations of the extended
  `e2e_windows_sandbox_file_identity_is_the_objects`, all in the workspace
  (issue `2026-10-05-a-workspace-directory-listing-reports-file-id-0-for-every-entry`, fixed in `aab70be626`).
- **The rule.** The shim's listings and handles follow the rule the adapter
  follows (§ 5.8 "File identity", `FsCore::object_identity_in_branch`). The
  daemon returns the object's index with an open
  (`FdOpenWindowsResponse::file_index`) and with each listed entry
  (`DirEntry::file_index`, on `Request::dir_read_with_identities`;
  `FsCore::readdir_all_with_identities` uses `child_identities_in_branch`,
  one lower listing per directory); the shim writes it into every reply that
  carries an identity and lists the two extended classes, the 128-bit form
  the index zero-extended. The interposed copy-up an open makes now pins the
  host identity on the node as `copy_up_from_lower` does
  (`register_lower_copyup_node`), so an unmodified file reports its host
  file's index before and after it is opened and written; a created file and
  an opened hard-link name report a branch node's.
- **Proof.** After the change (same run shape): `WS_A_ONE` listing, open and
  `FileInternalInformation` all `6000000002b622b7`, the host file's; `NEW`
  `0000800000000007` in every class; the e2e test passes on both transports.
  Unit tests: `FsCore`'s `an_interposed_open_and_listing_report_the_objects_identity`,
  the daemon's `test_daemon_windows_open_and_listing_report_each_objects_identity`,
  the shim's `file_identity::tests` and
  `write_dir_entries_to_buffer_reports_the_file_id_of_each_entry`, the proto's
  wire pins.
- **Not reproduced.** A ReFS host's 128-bit identifiers (`FileIdInfo` of the
  host file `…b622b7` is `0000000000b622b7_0000000000000002`, not the
  zero-extended 64-bit index); the overlay keeps the 64-bit index only, and
  in the sandbox every class names the same object. A handle the shim did
  not open (inherited, duplicated into another process) still reports its
  copy's index.
- **What it costs.** One extra enumeration of the lower directory per
  `NtQueryDirectoryFile` listing of a workspace directory with entries not
  yet in the branch; `FindFirstFileW` listings do not ask for identities.
  Not benchmarked.

### 2026-10-06 — A handle passed to another process reports its owner's identity

- **Measured.** `drive_alias_probe handoff` opens a workspace file, reads its
  identity, and hands a handle to a child four ways; on b079d924c, both
  transports, an unmodified and a created file: 48 violations. A handle opened
  inheritable was not inheritable (the daemon forwards every handle without
  the inherit flag; owner flags `0x0`), so the child found `ERR:6` or another
  object of its own at the value; a handle made inheritable, or duplicated
  into a suspended or a running child, reported the backstore copy
  (`6000000005b77d55`) where the owner reports the host file
  (`6000000002b77d4a`).
- **Changed.** Opens honour `bInheritHandle` / `OBJ_INHERIT` / CRT
  inheritance; the M3.10 announcement carries `PassedHandleIdentity` (the
  object's index and the passed handle's own kernel identity); the
  `CreateProcess*` hooks announce inheritable workspace handles for the
  suspended child; the receiver adopts an entry only for the handle it names,
  and resolves unknown handles from the identity hooks; a session-wide
  counter in a named section tells a running process that a handle was
  duplicated into it (`windows/passed_handles.rs`).
- **Proof.** After the change, every child reads the owner's identity in
  every class (`e2e_windows_sandbox_a_passed_handle_reports_its_owners_identity`
  passes on both transports); the shim log shows
  `PassedHandle[inherited-announce]` / `[adopted]` and, for the running
  child, `cross-process-reread: the announcement counter moved`.
- **What it costs.** One daemon round-trip per inheritable workspace handle
  at each child creation (none when no workspace handle is inheritable), one
  kernel identity query per adopted handle, and per unknown handle met by a
  close or identity hook a relaxed load of the counter — a re-read of the
  announcements only when it moved. A process that inherited workspace handles
  no longer opens the per-close resolve gate (Fix-2), because the counter
  signals later announcements. Not benchmarked.

### 2026-10-06 — An open reports whether it found the file or made it, as on the host

- **Measured.** `drive_alias_probe open` (every `CreateFileW` and
  `NtCreateFile` disposition, the last-error value and `Information` preset
  to 48879 so an untouched one shows) on a host file, one the program wrote
  and a missing one, on `origin/agents` b079d924c, both transports alike: in
  the workspace every successful `NtCreateFile` reported `FILE_OPENED` (1) —
  `FILE_SUPERSEDE` on an existing file 1 where the host reports 0, on a
  missing one 1 where the host reports 2, `FILE_OVERWRITE{,_IF}` 1 for 3 —
  a successful `CreateFileW(CREATE_ALWAYS / OPEN_ALWAYS)` of an existing file
  left 0 where the host leaves 183, and `CREATE_NEW` of an existing file
  failed 183 where the host fails 80. In a carve-out every answer matched
  except an exclusive create of an existing file (`CREATE_NEW`,
  `FILE_CREATE`), which succeeded with `FILE_CREATED` where the host fails
  80 / `STATUS_OBJECT_NAME_COLLISION`. Per transport, 20 violations of
  `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host` and 5 of
  the now-strict `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`.
- **Cause.** The shim opens a workspace object on a forwarded handle on its
  backstore copy, which the resolver has made before the daemon opens it,
  so neither the daemon's open nor the HANDLE could say whether the object
  existed; the shim wrote `Information = 1` and set no last-error value on
  success (what callers read, 0, is what the calls the shim made left). The carve-out's case is the WinFsp adapter's: WinFsp sends an
  exclusive create to `Create` whether or not the file exists, and `Create`
  opened the host file truncated.
- **The rule.** `FsCore::fd_open_windows_resolve_target` says whether the
  open made the object (`WindowsOpenTarget::created`), the daemon returns it
  (`FdOpenWindowsResponse::created`, one byte appended to the reply), and the
  shim reports it: `win32_open_last_error` (183 for a `CREATE_ALWAYS` /
  `OPEN_ALWAYS` open that found the file, else 0), `win32_open_failure`
  (`CREATE_NEW` of an existing file: 80), `nt_open_information`. The
  adapter's `Create` makes a carve-out file with `create_new` and answers
  `STATUS_OBJECT_NAME_COLLISION` for an existing one.
- **Proof.** Both e2e tests pass on both transports with the change. With
  each part reverted — the overlay answering "existed" for a file it made,
  the daemon ignoring the overlay, the shim's three mappings as before, the
  adapter's truncating open — 7 unit tests fail: `FsCore`'s
  `windows_open_created::a_missing_object_is_made_once`, the daemon's
  `open_created_tests::the_overlays_answer_is_reported_for_a_workspace_object`
  and `test_daemon_windows_open_says_whether_it_made_the_object`, the shim's
  `a_successful_open_reports_whether_it_found_the_file`,
  `an_exclusive_create_of_an_existing_file_fails_file_exists` and
  `an_open_reports_what_it_did_in_its_information`, and the adapter's
  `an_exclusive_create_of_an_existing_carveout_file_collides_and_leaves_it`.
- **What it costs.** Nothing measurable: one byte per open reply.

### 2026-10-06 — Sandboxed files report and keep their own attributes

- **Measured.** With `drive_alias_probe attrs` / `setattrs` / `semantics` and
  `e2e_windows_sandbox_files_report_and_keep_their_attributes` on b079d924c,
  both transports (305 violations each; the replace test, now comparing the
  attributes it printed, 36): a carve-out or read-only object reported
  `0x20` (`0x10` for a directory) on every route whatever the host's were; a
  workspace object `0x80` on path queries and listings and its backstore
  copy's `0x20` on a handle — the copy-up's clone is created
  `FILE_ATTRIBUTE_NORMAL`. `SetBasicInfo` on a carve-out object did nothing;
  `SetFileAttributesW` on a workspace object sent a POSIX `chmod` no Windows
  query reads. A read-only carve-out file was deleted on the host by a
  delete-on-close; a read-only workspace file opened for writing and was
  deleted; a hidden workspace file was replaced by an open that did not name
  it hidden (issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`).
- **Where the branch keeps them.** On the workspace object's copy in the
  backstore, with its data and times — not in the `FsCore` node. The
  forwarded handle is on the copy, so a handle query, `FILE_BASIC_INFO` and
  NTFS's own enforcement (read-only, hidden/system on overwrite) all work on
  it without the shim patching replies or keeping a second record in step.
  The interposed copy-up copies the lower object's attributes onto it
  (`FsCore::copy_lower_attributes_to_upper`, parents too); a create applies
  the open's (`fd_open_windows_resolve_target_with_attributes`; read-only
  only after the creating open has the copy). Path queries and listings read
  the copy's, or the lower object's while nothing copied it up
  (`interposed_file_attributes`, `listing_file_attributes`: at most one
  backstore and one lower listing per directory read).
- **Opens.** The shim now sends what the caller asked `NtCreateFile` for
  (`FdOpenRequest::windows`); the daemon opens the copy without data access
  for a metadata-only write (so a read-only attribute can be cleared and a
  delete reaches NTFS's refusal), passes the named attributes (NTFS merges
  them and refuses a hidden/system overwrite that does not name them),
  replaces them for `FILE_SUPERSEDE`, and reports `ERROR_ACCESS_DENIED` as
  `EACCES` instead of `EIO`. A delete-on-close the copy refuses no longer
  leaves the shim's pending-delete flag set.
- **Passthrough.** The WinFsp adapter reports the host object's attributes
  (`GetSecurityByName` too, minus a directory's read-only bit, which NTFS
  does not honour and WinFsp would) and `SetBasicInfo` sets attributes and
  times on a carve-out's host object.
- **Not done.** A branch object the adapter serves (reached past the shim)
  still reports `FILE_ATTRIBUTE_ARCHIVE`: the adapter's `FsCore` keeps no
  Windows attributes for its own nodes.
- **What it costs.** One `GetFileAttributesW` per interposed path query of a
  workspace object, up to two directory enumerations per listing, one
  `SetFileAttributesW` per copy-up and one extra daemon `lstat` per
  `DeleteFileW`. Not benchmarked.

### 2026-10-06 — An overlay-cache open keeps the host content and an exclusive create collides

- **Measured.** `drive_alias_probe open` with a read of the file after each
  open (`READ`), every `CreateFileW` and `NtCreateFile` disposition on a file
  of an `--overlay` cache only the host has, one the program wrote and a
  missing one, on `origin/agents` ec3e088bb, both transports alike (29
  violations each of the new
  `e2e_windows_sandbox_an_overlay_cache_open_behaves_as_on_the_host`): an
  `OPEN_ALWAYS` / `FILE_OPEN_IF` open of a host-cache file succeeded on an
  EMPTY file and reported having created it (`OK:0`, `OK:2`); `OPEN_EXISTING`,
  `TRUNCATE_EXISTING`, `FILE_OPEN` and `FILE_OVERWRITE` of it failed 1359 /
  `0xc00000e5`; `CREATE_ALWAYS`, `FILE_SUPERSEDE`, `FILE_OVERWRITE_IF` reported
  a new file; a missing file was 1359 instead of 2; an exclusive create
  (`CREATE_NEW`, `FILE_CREATE`) of a missing file failed 1359 / `0xc00000e5`,
  and of a file the session wrote succeeded (`OK:0`, `OK:1`) where the host
  fails 80 / `0xc0000035`. The host cache itself was never changed.
- **Cause.** `FsCore::fd_open_windows_resolve_target`'s overlay-cache arm
  returned, for any write intent, the session path under the backstore without
  copying the host file there, and `created: None`; the daemon then opened
  that missing path itself — `OPEN_ALWAYS` made it empty, `OPEN_EXISTING`
  failed and the failure was sent as `EIO` — and opened `O_CREAT | O_EXCL`
  `OPEN_EXISTING` on the premise, true only of the workspace arm, that the
  resolver had made the file.
- **The rule.** `FsCore::fd_open_windows_overlay_cache` treats the cache as an
  overlay of two layers: an exclusive create collides with either layer and
  makes a missing file in the session; an open without `O_CREAT` of a missing
  file is `NotFound`; an open that may change a host-only file is served on a
  copy of it (`fd_open_copy_up`, now with `may_decline = false`: no fallback
  serves an overlay-cache write, so the copy-up bound does not apply); and it
  says whether the open made the file. The daemon opens a resolver-decided
  exclusive create `OPEN_EXISTING` and one of an object it opens itself
  `CREATE_NEW`, whose collision `create_file_error_errno` reports as
  `EEXIST`.
- **Proof.** The e2e test passes on both transports with the change, as do
  `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`,
  `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host` and
  `sandbox_path_classes::overlay_cache_reads_host_data_writes_stay_session_local`.
  With the resolver as before, all five `agentharborfs-core`
  `windows_overlay_cache_open` tests fail; with only the copy-up bound
  restored (`may_decline = true`) on a backstore declared unable to clone,
  `a_large_host_cache_file_is_copied_whatever_the_copy_up_bound` fails
  `ForwardingUnavailable`; with the daemon's `CREATE_NEW` answer as before,
  `open_created_tests::the_daemons_own_open_answers_for_an_object_it_opens_itself`
  fails; `a_failed_open_keeps_its_cause` pins `create_file_error_errno`'s
  mapping, which `EEXIST` for a collision depends on.
- **What it costs.** One copy of a host-cache file on its first
  write-capable open in a session, which is what § 5.2 row 2 specifies.

### 2026-10-08 — Listings and by-name queries report what an open reports: one record per object

- **Measured.** With the new `drive_alias_probe meta` and
  `e2e_windows_sandbox_listings_report_what_an_open_reports` on `agents`
  d3e7c9e99, both transports alike (2392 violations): a workspace directory
  listing (`FindFirstFile*`, every `NtQueryDirectoryFile{,Ex}` class)
  reported each entry's size from the overlay's node — `0` for a file the
  session created or wrote through its forwarded handle, which writes the
  backstore copy and never the node, the lower file's for one it truncated or
  extended — the allocation size equal to the size, and every time `0`. A
  by-name query (`GetFileAttributesExW`, `NtQueryFullAttributesFile`)
  reported the lower file's size for a copied-up file
  (`overlay_workspace_size_if_passthrough` reads the lower layer when the
  node has no streams), a 4 KiB-rounded allocation, and the node's times.
  Two more differences sat behind them: the copy-up an open makes gave the
  copy the time of the copy-up, so an untouched file's first open reported
  new times; and an append-only open (`FILE_APPEND_DATA` alone) was given a
  `GENERIC_WRITE` handle on the copy, so the append overwrote the start of
  the file. And the first `NtQueryDirectoryFile` of a scan that matched
  nothing answered `STATUS_NO_MORE_FILES` (so `FindFirstFileA` failed 18, not
  2), and `FindFirstFileW` of `<dir>\` listed the directory (agent-harbor-pm
  issues of 2026-10-07).
- **The rule.** An object's attributes, size, allocation size and four times
  are one record (`agentharborfs_core::ObjectMetadata`), kept where its data
  is: the host object until the session copies it up, its backstore copy
  afterwards. `FsCore::object_metadata_in_branch` /
  `interposed_object_metadata` read it for a by-name query (one handle, one
  `FileAllInformation`), `child_metadata_in_branch` /
  `listing_object_metadata` for a listing (one enumeration of the copy's
  directory and one of the lower directory, as the attributes already did);
  the attribute functions are now projections of it. It travels as
  `LstatResponse::windows` / `DirEntry::windows` (`WindowsMetadata`,
  appended), and the shim fills every reply from it
  (`windows/object_metadata.rs`). A link node's record is its own times,
  which the placeholder an open of the link itself is served on is given at
  every such open (a WinFsp run showed a junction whose change time moved
  after its placeholder was made: listing and handle disagreed). A host
  link copied up keeps the host link's four times: the node took `std`'s
  metadata, whose "ctime" on Windows is the creation time. The
  copy-up gives the copy the lower object's times and keeps the parent copy's
  (`keeping_parent_times`); the daemon opens an append-only open's copy
  append-only.
- **Proof.** The e2e test passes on both transports with the change, and
  `e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host` with the
  `stat` known gaps for written files and missing names removed. Unit tests
  that fail without the change: `FsCore` `tests/windows_metadata.rs` (written
  and created files, copy-up times, a copied directory's times), the shim's
  `object_metadata::tests`, `write_dir_entries_to_buffer_reports_what_an_open_reports`,
  `an_empty_query_that_starts_a_scan_is_no_such_file`,
  `a_find_pattern_ending_in_a_separator_has_no_name`, the daemon's
  `append_only_tests`, the proto's
  `test_lstat_and_dir_entries_carry_windows_metadata`.
- **What it costs.** A by-name query of a workspace object opens one handle
  for `FileAllInformation` instead of `GetFileAttributesW` (same count); a
  listing reads nothing more (the enumerations it already made carry the
  sizes and times); a copy-up sets the copy's times and restores its
  parent's (two `FILE_BASIC_INFO` sets). Not benchmarked.
- **Not done.** A copy's allocation size is the backstore's: a block clone allocates whole
  clusters, so it can change when an open first copies an object up — and on
  ReFS the clone rounds the host file's own allocation up too (8 → 4096 for a
  5-byte file, measured by `tests/windows_metadata.rs`).

### 2026-10-08 — The census identity is checked on one cut of both files

- **Measured.** `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified`
  failed intermittently on `agents` (1 of 3 runs of one build; two other
  agents' full-binary runs) with the census a few operations _ahead_ of the
  aggregate counters: 740 vs 738 `get_security_by_name`, 770 vs 767
  `get_file_info`. In all four retained failures the counters and census
  files the host left behind agree exactly, for every censused op.
- **Cause: the test, not the accounting.** The two files come from two
  publishers on two cadences (100 ms and ≥ 1 s). The test quiesced each on its
  own — counters first, census a second or more later — which proves each
  settled, not that both describe the same moment. The mount stays visible to
  host processes after the sandbox child exits, and every census on this host
  carries rows from `svchost.exe` and `MsMpEng.exe` naming the `.exe` images
  the workload ran; operations landing between the two reads appear in the
  census only. Which late operations those were is inferred (the census has
  no timestamps); that the files agree once settled is measured. Not
  attributable to the recent shim changes: the product's two increments sit
  side by side and the settled files agree.
- **Fix.** `coherent_counters_and_census` reads the counters, the census, and
  the counters again, and accepts the pair only when the counters did not
  move, retrying at most 10 times. It does not assume the identity it feeds:
  a callback that bumps one side without the other still fails the check.
  Unit tests (`coherent_counters_and_census_*`) script the failure's sequence,
  a settled disagreement (returned unchanged) and a mount that never settles.
- **Proof.** One build, `nextest --stress-count 6` each way. With the
  bracket bypassed (the old single read of each file): 5 of 6 iterations fail
  the identity (733/729, 733/731, 782/771 `get_file_info`, 730/728, 733/731).
  With it: the bracket fired in 4 of 6 iterations, each time on 2–4 late
  `get_security_by_name` operations, all `*_overlay` (served out of the
  branch, e.g. the compiled probe), and the identity held in every iteration
  that ran; the sixth failed earlier, on an unrelated defect — the test's own
  host could not mount `Z:` (`STATUS_OBJECT_NAME_COLLISION`) and
  `WinFspHost::start_with_args` reported ready on another host's control
  file (agent-harbor-pm
  `issues/2026-10-08-a-dedicated-winfsp-host-reports-ready-when-another-host-owns-its-drive-letter.md`).
  The scripted unit test fails the same way with the bracket bypassed
  (738 vs 740).
- **New hazard 30. Two separately quiesced files are not one snapshot.** Any
  identity between the op counters and the census — in a test, or
  `bench/escape_census.py --counters` over files from a host that was killed
  between publications — needs both sides from one cut. Hazard 11 is the same
  race at the baseline.

### 2026-10-09 — An unchanged directory reports the host directory's times

- **Measured.** `drive_alias_probe listing-access` now prints the four times
  of every step (and `times` reads them by name, opening nothing). On `agents`
  cdbe7e8e2, both transports, temp root on `C:` (NTFS, last-access updates on)
  and on the `D:` Dev Drive (ReFS), against the same steps on the host: a
  workspace directory below the root reported the host directory's times by
  name and by handle until the session changed it (the copy-up already kept
  them). Three things did not: the workspace root, whose copy is the
  backstore root made with the session (by handle the session start's times,
  by name the host root's; a create in it moved only the former); `deep`
  above a `deep\inner` the session opened and created in, whose copy's
  last-access time moved on NTFS — every open and create called
  `std::fs::create_dir_all` on the copies above it, and an attempt to create
  a name a directory already holds moves that directory's last-access time on
  NTFS (measured on the host with `os.mkdir`); and a create in a directory the
  session had not opened, which left it reporting the host's times (its copy
  was given them only when its node was registered, after the create).
  `e2e_windows_sandbox_a_directory_is_listed_when_read_not_when_opened`,
  extended to these directories: 10 violations on `C:`, 8 on `D:`.
- **Does an unchanged directory need a copy at an open?** On the interpose
  transport, yes: the daemon forwards a handle, and it must be on an object
  the session owns — one on the host directory would let a relative
  `NtCreateFile` the shim does not see create in the host workspace, and
  would go on reporting the host directory after the session changed it. The
  copy costs little next to the open (`FsCore` alone, 300 directories): a
  first open, which makes the copy and gives it the host's attributes and
  times, 0.66–0.97 ms per directory on `C:` and 0.25 ms on `D:`; a later
  open 0.10 / 0.05 ms; a query by name 0.12–0.13 / 0.07 ms. So the copy stays,
  made as a copy-up makes one (`FsCore::copy_up_directory_chain`): the host
  directory's record, the nearest directory above keeping its times, and,
  for a create, before the new object is made in it. The root's copy is given
  the host root's record when the session's first process registers
  (`FsCore::copy_up_root`), and is the root's record from then on.
- **`make_dir_all`.** Asks whether a directory is there before creating it;
  for a directory that is there it is also cheaper than `create_dir_all`,
  which tries the create first: 13–16 µs against 65–80 µs per directory on
  `C:`, 5.3 µs against 8.3 µs on `D:`.
- **Proof.** The extended e2e test passes on both volumes and transports;
  unit tests `FsCore` `tests/windows_directory_times.rs` (3) fail without
  the change — all three with the temp root on NTFS, two on ReFS, where the
  last-access time a failed create would move is not recorded. With the temp
  root on `C:` it also clears the 24 last-access violations
  `e2e_windows_sandbox_listings_report_what_an_open_reports` had there (40 →
  16; the 16 left are a directory's listed allocation size, which on NTFS the
  host lists as 0 and reports as 8 on an open, pre-existing).
