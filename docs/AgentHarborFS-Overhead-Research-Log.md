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

| Mechanism                                           | Spec                                                     | What it says                                                                                                                                                                                            |
| --------------------------------------------------- | -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| FD forwarding is the primary path                   | `specs/Public/AgentHarborFS/AgentHarborFS-Core.md:41-56` | `fd_open(req)` materializes an upper entry and returns a **transferable upper handle**; on Windows it is "duplicated via `DuplicateHandle` to shim process". The kernel then serves I/O on that handle. |
| KBP (the WinFsp mount) is a **fallback**            | `AgentHarborFS-Core.md:54`                               | "**Fallback (KBP only, never real syscalls)**: When forwarding is unavailable, the shim falls back to the **mounted AgentHarborFS volume (KBP)** for that process."                                     |
| …used only when forwarding is declined              | `Local-Sandboxing-on-Windows.md:199`                     | "Hidden **WinFsp KBP fallback mounts** exist only for correctness when FD forwarding is declined."                                                                                                      |
| …and it is expected to be rare                      | `Local-Sandboxing-on-Windows.md:245`, `:903`             | The shim "may fall back to a hidden AgentHarborFS/WinFsp mount"; observability is expected to report "forwarded-handle vs hidden-mount **fallback rates**".                                             |
| Declining is a bounded, specific condition          | `AgentHarborFS-Core.md:47-50`                            | Forwarding is declined with `FORWARDING_UNAVAILABLE` only when the file exceeds `interpose-max-copy-bytes` **and** reflink is unavailable.                                                              |
| The shim is the security boundary, not the redirect | `Local-Sandboxing-on-Windows.md:303`                     | "subst is NOT the primary isolation mechanism in `agentharborfs-interpose` mode — the shim's hook coverage is."                                                                                         |

**Read correctly, these describe interpose mode's internals**, not a ranking of
the two transports: within an interpose session, opens should be forwarded
handles served by the kernel, and the mount should carry only the bounded T8 case.
That is what makes interpose usable as an instrument. It says nothing about
WinFsp-the-product, which is the shipping transport regardless.

### The spec already states the performance contract — and names it

`specs/Public/AgentHarborFS/AgentHarborFS-Core-Testing.md:12-19` defines the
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

`specs/Public/AgentHarborFS/` — 30+ documents. The ones bearing directly on this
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

Plus `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` for the sandbox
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

`specs/Public/AgentHarborFS/Cygwin-Binary-Rebasing.md:56-63` asserts: "The WinFsp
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
