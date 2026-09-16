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
single `gcc.exe` from exactly that source. A global assertion would fail for a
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
