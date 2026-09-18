---
title: Static-Binary Command Interception — macOS strategy
status: Strategy chosen (tiered); Tier-1 guard implementable now; Tier-4 inject empirically re-validated + real-grok re-sign validated (see §Empirical validation, §Follow-up)
last_updated: 2026-07-20
---

<!-- cspell:ignore ptrace seccomp EXC dyld DYLD interpose fishhook entitlement notarize notarizable amfi AMFI SIP posix mach vm thread pid gettask debugserver Mach-O dylib LC dylinker DYLINKER MH svc csrutil xnu KERN codesign codesigned Darwin arm mmap sw uid usleep fptr spawnattr otool TeamIdentifier dvvv gta adhoc FsKit bputil systemextensionsctl nvram Ikram Wardle systemextension libEndpointSecurity libbsm Tart Tahoe khronokernel auxKC OVMF OpenCore Packer -->

# Static-Binary Command Interception on macOS

This is the macOS companion to
[Static-Binary-Command-Interception.md](Static-Binary-Command-Interception.md)
(the Linux design). It **picks the macOS mechanism** and records the milestones.

## Why macOS is not a mechanical port of the Linux hybrid

The Linux capability rests on a **transparent syscall-trap**: `ptrace`
suspended-start, `PTRACE_SYSCALL` / `PTRACE_EVENT_SECCOMP`, `seccomp-BPF`
`RET_USER_NOTIF`/`RET_TRAP`, and in-process body-patching of the target's own
`svc`/`syscall` sites. macOS has **none** of these:

- no `PTRACE_SYSCALL`-style pre-syscall stop (`ptrace` on macOS is vestigial —
  `PT_ATTACH`/`PT_CONTINUE` only, no syscall stops);
- no `seccomp` and no `EXC_SYSCALL` Mach exception;
- interception is dyld-symbol-level (`__DATA,__interpose` / fishhook /
  `mach_vm_remap` body-patch), which a **static** or non-symbol-routed `svc`
  bypasses entirely — exactly the LD_PRELOAD-immune class this initiative targets.

So macOS is **strategy-first**, not a port. The analysis below is grounded in
codetracer's MCR macOS work (`~/m/dev/codetracer-specs/Recording-Backends/
Multi-Core-Recorder/{MCR-macOS-Replay-Symmetry-Options.md,MCR-macOS-Stage0-Inject.md,
MCR-Stage0-macOS-Audit.md}`), an internal analysis reported as host-verified on
Apple-Silicon macOS 26.

> **Correction (2026-07-19).** The mechanism (c) constraints below were taken
> from that MCR analysis. They have since been **independently re-tested on this
> repository's own dev host and partly SUPERSEDED** — specifically, the
> cross-process inject works with **SIP enabled** and needs **no** private
> entitlement; the only gate is the target's `get-task-allow`. See
> [§Empirical validation](#empirical-validation-2026-07-19-this-repositorys-dev-host)
> for the exact environment, method, and reproducible results. Each claim below
> carries an evidence tag: `[empirically validated here]` or
> `[per MCR / Apple docs, not reproduced here]`.

## The three candidate mechanisms (host-verified constraints)

| Mechanism                                                                                                             | Entitlements                                                                                                         | SIP                                         | Works on unmodified **hardened/notarized** third-party agent?                                              | Can **rewrite** an exec?                                                                                           |
| --------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------- | ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| **(a) Cooperative compile-time link**                                                                                 | none                                                                                                                 | on or off                                   | only if we (re)build the agent                                                                             | yes (full)                                                                                                         |
| **(b) EndpointSecurity `AUTH_EXEC` observer**                                                                         | `com.apple.developer.endpoint-security.client` (Apple-granted provisioning entitlement)                              | on                                          | yes (observe)                                                                                              | **no** — observe / allow / **deny** only                                                                           |
| **(c) Cross-process inject** (`posix_spawn(START_SUSPENDED)` + `task_for_pid` + `mach_vm_write` + `thread_set_state`) | **none needed on the injector** [validated here]; NOT the private `thread-set-state` (it breaks launch under SIP-on) | **on** — works SIP-enabled [validated here] | **no** — gated by the _target_ carrying `get-task-allow` (stock notarized agents lack it) [validated here] | yes (full task-port control; the inject+execute _primitive_ is validated, a full routing runtime is not yet built) |

Facts about (c), tagged by evidence:

- **[empirically validated here — supersedes the MCR claim]** (c) works with
  **SIP enabled** and needs **no private entitlement**. The PC-hijack
  (`thread_set_state`) returns `KERN_SUCCESS` and the injected RX code executes
  with the injector holding **`cs.debugger` OR no entitlement at all**. Adding
  the private `com.apple.private.thread-set-state` instead makes AMFI **kill the
  injector at launch** under SIP-on (an ad-hoc / non-platform binary may not
  carry a `com.apple.private.*` entitlement). The **sole gate is the _target_
  carrying `com.apple.security.get-task-allow`**: with it, inject works (even a
  hardened-runtime target); without it, `task_for_pid` returns `KERN_FAILURE`.
  Release/notarized third-party agents lack `get-task-allow`, so they remain out
  of scope; agents **we** build+sign with `get-task-allow` are injectable on
  stock SIP-on end-user Macs. (Scope: only the inject+execute _primitive_ was
  proven — see §Empirical validation. The MCR "needs SIP-off + the private
  entitlement, and injected RX is non-executable / `EXC_GUARD`s" conclusion did
  **not** reproduce here; that analysis may have tested a non-`get-task-allow`
  target or the private-entitlement-under-SIP-off path.)
- **[per MCR analysis, not independently reproduced here]**
  **`DYLD_INSERT_LIBRARIES` interposition is silently defeated** on the target
  class we care about: SIP strips `DYLD_*` for platform binaries; the **hardened
  runtime ignores `DYLD_*`** unless the target carries
  `com.apple.security.cs.allow-dyld-environment-variables`; **library
  validation** rejects a differently-signed inserted dylib unless the host
  carries `com.apple.security.cs.disable-library-validation`. And a **static**
  Mach-O (no `LC_LOAD_DYLINKER`) never runs dyld at all. This is the macOS
  analogue of "`LD_PRELOAD` is structurally ineffective." (The static /
  no-dylinker detection is the part **we** implemented + validated — see the
  Mach-O sniffer below; the DYLD-strip / library-validation specifics are the MCR
  claims not re-tested here.)
- **[per MCR analysis, not independently reproduced here]**
  **`mach_vm_remap` body-patch of shared-cache stubs is blocked** (the shared
  region is `max_protection = R`; cross-process `mach_vm_protect` to add W/X
  returns `KERN_PROTECTION_FAILURE`). It works only on a target's **own**
  (non-shared-cache) image text. (Note: since (c) now works with SIP-on + a
  `get-task-allow` target — validated below — a body-patch of the target's _own_
  text under those conditions is worth re-testing; not yet done here.)
- **[per MCR analysis + Apple docs, not independently reproduced here]** **(a)
  is the only zero-entitlement, ship-anywhere, full-rewrite path**, but by
  definition it is not "unmodified" — it needs build-time integration, so it
  applies to agents **we** build, not stock third-party binaries. _(Note: (c)
  inject, re-validated below, now reaches agents we build+sign with
  `get-task-allow` **without** build-time source integration — a materially
  wider first-party path than (a).)_
- **[per Apple docs, not independently reproduced here]** **(b)** is a
  shippable-to-SIP-on posture against binaries we do not own, but
  EndpointSecurity can only observe / allow / **deny** an `AUTH_EXEC`; it
  **cannot rewrite** the argv. It needs the Apple-granted
  `com.apple.developer.endpoint-security.client` provisioning entitlement and a
  system-extension host. (Entitlement/capability per Apple's EndpointSecurity
  documentation; not exercised here.)

## Empirical validation (2026-07-19, this repository's dev host)

Everything in this section was **run and observed directly** on the host below;
nothing here is inferred. The reproduction sources are the two throwaway smokes
`inject_debugger_smoke.c` (primitive chain) and `inject_exec_smoke.c` (does the
injected RX actually execute) — they can be committed as a gated macOS test.

**Environment (captured with `sw_vers`, `uname -a`, `csrutil status`):**

- macOS **26.5.1** (build **25F80**); Darwin **25.5.0**, kernel
  `xnu-12377.121.6~2 RELEASE_ARM64_T6031`; **Apple Silicon (arm64, T6031)**.
- **System Integrity Protection: ENABLED** (`csrutil status` → "enabled").
- `clang` 21.1.8; all binaries **ad-hoc codesigned** (`codesign -s -`); the
  injector run as a child subprocess so a fatal exception is contained.

**Method.** The victim is a trivial **dynamically-linked** C program
(`int main(void){ usleep(400000); return 0; }`) — _not_ a static or Go binary —
`posix_spawn`ed with `POSIX_SPAWN_START_SUSPENDED`. The injector performs the
Tier-(c) chain: `task_for_pid(mach_task_self(), child, &task)` →
`mach_vm_allocate` + `mach_vm_write` (a `b .` / `brk #0` stub) +
`mach_vm_protect(RX)` → `task_threads` + `thread_get_state` /
`thread_set_state` (PC set via `__darwin_arm_thread_state64_set_pc_fptr`, i.e.
PAC-signed) → `task_resume`, then reads the thread PC / `waitpid`s the child.

**Results** (each reproducible; `kr` = `kern_return_t`):

| Injector entitlement                           | Target entitlement                         | Observed                                                                   |
| ---------------------------------------------- | ------------------------------------------ | -------------------------------------------------------------------------- |
| `cs.debugger`                                  | `get-task-allow`                           | full chain `kr=0`; **injected RX executed** (post-resume PC == stub addr)  |
| `cs.debugger`                                  | ad-hoc, no entitlements                    | `task_for_pid` → **`KERN_FAILURE`** (denied)                               |
| `cs.debugger`                                  | hardened runtime, **no** GTA (≈ notarized) | `task_for_pid` → **`KERN_FAILURE`** (denied)                               |
| `cs.debugger`                                  | hardened runtime **+ `get-task-allow`**    | full chain `kr=0`; **injected RX executed**                                |
| **none** (unentitled injector)                 | `get-task-allow`                           | full chain `kr=0`; **injected RX executed**                                |
| `cs.debugger` **+ private `thread-set-state`** | `get-task-allow`                           | **injector killed at launch** (SIGKILL/137, zero output) — AMFI rejects it |

> **Caveat on the hardened+GTA row.** That the injected RX _executes_ under
> hardened runtime is a property of this **trivial** victim and does **NOT**
> generalize. On the **real grok binary** (also `flags=0x10002 adhoc,runtime`),
> the identical inject leaves `task_for_pid` / `thread_set_state` succeeding but
> the child is **killed (signal 9) on resume** — AMFI's code-signing enforcement
> refuses the unsigned injected page. See §Follow-up. **Injecting into a real
> hardened app requires dropping hardened runtime.**

**Validated conclusions (this environment):**

1. The cross-process inject **works with SIP enabled**.
2. It needs **no private entitlement**; the injector works with `cs.debugger`
   _or_ with **no entitlement at all**. Adding `com.apple.private.thread-set-state`
   **breaks launch** (AMFI kills an ad-hoc binary carrying a `com.apple.private.*`
   entitlement under SIP-on).
3. The **sole gate for `task_for_pid` is the target's
   `com.apple.security.get-task-allow`** — with it the port is granted (even for a
   hardened-runtime target); without it `task_for_pid` returns `KERN_FAILURE`.
4. Injected RX **executes on a non-hardened target**. On a **hardened-runtime
   target it is killed** (AMFI code-signing enforcement) — proven on real grok in
   §Follow-up — so injecting into a hardened app requires re-signing it **without**
   hardened runtime. (The trivial victim happened to execute injected RX even when
   hardened-signed; a real hardened app does not — do not rely on the toy row.)

**NOT proven here (explicitly out of scope of this validation):**

- Only the inject-and-execute **primitive** (a spin-loop stub) was proven — **not**
  a full command-routing runtime (loading a dylib, hooking the agent's own exec,
  routing to the daemon). That is further engineering.
- The victim was a trivial **dynamic** C binary — **not a static / Go binary**.
- Only **SIP-on** was tested, with a **same-uid, self-spawned** child and a
  **pre-`main`** hijack at the suspend point.
- Whether the injected code can do **useful routing work** (vs a spin-loop) — see
  §Follow-up: launch + inject on the real grok copy is proven; a full intercepted
  agent turn is not yet built.

**Separately reported, NOT reproduced here (do not treat as established in this
document):** the team reports that code injection into **statically-linked Go**
processes was validated on a **different, SIP-off machine**. That is a distinct
environment (SIP off; static-Go target) and was not run as part of this
write-up; it needs its own captured environment + method before being folded in
as validated here.

**Authoritative references for the mechanism** (our reading; the _behavior_
above is the hard evidence):

- Apple entitlements `com.apple.security.get-task-allow` and
  `com.apple.security.cs.debugger` — Apple Developer documentation (Hardened
  Runtime exceptions / debugging).
- `task_for_pid` caller/target policy — Apple's open-source **XNU**
  (`apple-oss-distributions/xnu`, `bsd/vm/vm_unix.c`: `task_for_pid` /
  `task_for_pid_posix_check`), with entitlement validity gated by the AMFI kext
  (`AppleMobileFileIntegrity`).
- System Integrity Protection — Apple Platform Security ("System Integrity
  Protection").

### Follow-up — the real grok binary and re-signing

The primitive above was proven on a **trivial self-built victim**. The remaining
question is what happens to a **real, closed-source, shipped agent**. Tested here
on **2026-07-20**, same host (this M3, macOS 26.5.1 / build 25F80, arm64 T6031,
**SIP enabled**), against `grok 0.2.103 (89c3d36fb6f1)`, the macOS-arm64 build
installed via `curl -fsSL https://x.ai/cli/install.sh | bash`.

**As shipped, grok is not injectable.** `codesign -dvvv` / `otool` report:

- `Mach-O 64-bit executable arm64`, **dynamically linked** (it links
  CoreFoundation and friends — unlike the Linux build it is not a static ELF);
- `flags=0x10000(runtime)` — **hardened runtime**;
- `TeamIdentifier=5Y6N3AJ54S` with a Developer ID signature, **notarized**;
- an **empty entitlement set** — in particular **no
  `com.apple.security.get-task-allow`**.

Because it lacks `get-task-allow`, `task_for_pid` on an as-shipped grok returns
`KERN_FAILURE` — it is exactly the "hardened, no `get-task-allow`" boundary case
from the table. The Tier 1 guard therefore correctly routes it to ACP.

**A re-signed copy is injectable — but only with hardened runtime dropped.**
Re-signing a _copy_ ad-hoc with `get-task-allow`:

- `codesign -f -s - --entitlements gta.plist grok` (a plist granting only
  `com.apple.security.get-task-allow`) yields `flags=0x2(adhoc)` — **hardened
  runtime is gone**. The copy still **runs correctly** (`grok --version` prints
  the identical `grok 0.2.103 (89c3d36fb6f1)`), and the inject smoke now reports
  `injected RX EXECUTED` against it. So the full launch-suspended → `task_for_pid`
  → `mach_vm_write` (RX) → `thread_set_state` → resume chain works on a real
  agent copy.
- Re-signing **while preserving hardened runtime** (`codesign -f -s - -o runtime
--entitlements gta.plist`, giving `flags=0x10002(adhoc,runtime)`) still lets
  `task_for_pid`/`thread_set_state` succeed (`get-task-allow` is present), but the
  child is **killed by signal 9 on resume** — AMFI code-signing enforcement
  refuses to execute the injected (unsigned) RX page in a hardened process. This
  is the same kill observed in the "hardened + `get-task-allow`" table row and is
  why that row's "inject executes" reading does **not** generalize past a
  trivial victim.

**Entitlements lost to re-signing.** grok ships with **none**, so re-signing
loses **no functional entitlement**. What re-signing _does_ strip is the
**Developer ID identity and Team ID, the notarization ticket, and (necessarily
for injection) the hardened runtime** — the copy becomes ad-hoc-signed and
un-notarized. General caveat for other agents: `codesign --entitlements`
**replaces** the entitlement set rather than merging, so an agent that carries
_functional_ entitlements must have them dumped (`codesign -d --entitlements -`)
and re-included, or it will lose them.

**Still not proven here:** a full intercepted agent _turn_ (the injected page so
far runs our stub, not a command-routing runtime); whether grok performs deeper
self-integrity checks during a real session (only `--version` was exercised); and
the product / terms-of-service acceptability of shipping a re-signed copy of a
notarized third-party binary.

### Outstanding — re-run the full matrix on a SIP-off host

**Everything above was validated with SIP _enabled_.** An outstanding task is to
re-run the entire status matrix on a **SIP-off** machine and record the deltas,
because several gates are SIP-sensitive and the SIP-off answer is what governs a
developer-workstation deployment (and reconciles the team's separate,
not-yet-reproduced-here static-Go-inject-on-SIP-off report).

**The SIP-off host can be a Tart VM, not dedicated hardware (researched
2026-07-20).** An Apple-Silicon Tart / Virtualization.framework guest has its own
independent SIP state, disabled from the guest's recoveryOS (`tart run
--recovery` → `csrutil disable` → reboot; `nvram boot-args="amfi_get_out_of_my_way=0x1"`
for the AMFI-sensitive cases) — the host's SIP stays on. See the Tier 3 "Where to
run it" note for the full recipe and the userspace-vs-kext caveat. This is the
practical way to run this whole matrix. Specifically verify, SIP-off:

- **All six §Empirical-validation cases** — re-run the entitlement × target
  matrix and note which gates relax (in particular whether the private
  `com.apple.private.thread-set-state` injector, which AMFI kills at launch under
  SIP-on, is now allowed).
- **The hardened-runtime kill** — does a hardened target with `get-task-allow`
  still kill the injected unsigned RX page (signal 9 / AMFI) with SIP off, or does
  SIP-off let it execute? This decides whether the "drop hardened runtime to
  inject" requirement is SIP-on-only.
- **Real grok as shipped** — does `task_for_pid` on an unmodified (hardened,
  notarized, no `get-task-allow`) grok succeed with SIP off? If so, the
  no-re-sign path opens on dev workstations.
- **The MCR-claimed blocks not reproduced here** — `DYLD_INSERT_LIBRARIES`
  interposition, library validation, and the `mach_vm_remap` shared-cache
  body-patch (`KERN_PROTECTION_FAILURE`) — confirm their SIP-off behavior.
- **The team's static-Go SIP-off inject** — reproduce it directly on this matrix
  so the result can be promoted from "reported" to "validated here."

Capture the same evidence detail as §Empirical validation (host build, method,
per-case `kern_return` / signal), and fold any superseding results back into the
table and the tier decisions.

## Decision — a tiered strategy

There is **no macOS mechanism that transparently rewrites the commands of an
unmodified, hardened, notarized third-party agent and ships to SIP-on end
users.** (The Linux hybrid's defining capability has no macOS equal — this is a
platform limitation, not a gap in our implementation.) We therefore adopt a
**tiered** strategy, matching each agent class to the strongest mechanism it
admits, and — most importantly — **never silently leaking** a DYLD-immune
agent's file/command I/O to the host:

- **Tier 1 — the static-binary GUARD (shipped default; implementable now).**
  Detect a DYLD-immune macOS agent (a **static** Mach-O with no
  `LC_LOAD_DYLINKER`, or a hardened-runtime binary that strips `DYLD_*`) and
  **fail loud → fall back to ACP**, exactly as the Linux guard does for
  LD_PRELOAD-immune ELFs. This closes the real correctness hole (see the Mach-O
  sniffer below): today macOS assumes `DYLD_INSERT_LIBRARIES` always works, so a
  static/hardened agent's writes would silently hit the host FS. This is the one
  tier that needs **no entitlement, no SIP change, no Apple grant**, and it is
  what makes the SSH-remote macOS-target path (M5) safe.
- **Tier 2 — cooperative compile-time link (for agents WE build).**
  Zero-entitlement, works SIP-on / hardened / notarized / static-Go. Link the
  command-route runtime into our own agent images (fishhook +
  `-Wl,-no_fixup_chains`, per MCR §E.6, because dyld4 ignores a main-image
  `__DATA,__interpose`). This gives full rewrite parity for first-party agents.
- **Tier 3 — EndpointSecurity `AUTH_EXEC` observer (optional; observe/deny).**
  For unmodified agents where observe-and-gate is enough: a system extension
  authorizes each exec against the same allowlist the Linux path uses, and
  **denies** a disallowed exec (it cannot rewrite it). Requires the
  Apple-granted `com.apple.developer.endpoint-security.client` entitlement.
  Documented as a **separate effort**; not on the default path.

  **Provisioning cost (researched 2026-07-20).** Unlike the FsKit / File-Provider
  capabilities we already enable self-serve, the ES client entitlement is a
  **managed / restricted** entitlement: it is **not** a self-serve checkbox. Apple
  requires a **manually reviewed request** via the System Extension / Endpoint
  Security request form (`developer.apple.com/contact/request/system-extension/`);
  the "Additional Capabilities → Endpoint Security" toggle in the developer portal
  only appears **after** Apple approves the team, so the checkbox is the _result_
  of the grant, not a substitute for it. **Development and distribution are
  separate reviews** — a dev grant does not imply a distribution grant, ES clients
  are **Developer ID only** (not Mac App Store, no macOS enterprise-distribution
  path), and turnaround is variable with no published SLA. The only no-approval
  route is **local testing with SIP disabled** (ad-hoc / self-signed).
  (Sources: Apple's entitlement doc
  `developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.endpoint-security.client`
  and "Signing a daemon with a restricted entitlement"; corroborated by Apple DTS
  statements in the Apple Developer Forums, e.g. threads 133494, 700725, 750408, 759149. Apple's JS-rendered doc pages did not extract cleanly for archival, so
  the process detail leans on the authoritative first-party DTS forum posts.)
  Net: Tier 3 carries a real **Apple-gated lead time and approval risk** — plan
  for it, do not assume a click-through like FsKit.

  **SIP-off self-signed dev path (researched 2026-07-20) — unblocks Tier 3 work
  now, without waiting on Apple.** On a **SIP-disabled** host we can build, ad-hoc
  self-sign, and run a working ES `AUTH_EXEC` observer whose `es_new_client()`
  succeeds — **no Apple grant, no provisioning profile**. SIP-off relaxes exactly
  one gate: the requirement that a _provisioning profile_ vouch for the restricted
  entitlement. The other `es_new_client` gates are orthogonal to SIP and **still
  apply**, so the recipe is:
  - the entitlement is **still embedded** in the self-signature (SIP-off does not
    skip the check, it just accepts a self-vouched claim):
    `codesign --force --sign - --entitlements es.plist ./es_client` with
    `com.apple.developer.endpoint-security.client = true`;
  - the client runs **as root** (else `ES_NEW_CLIENT_RESULT_ERR_NOT_PRIVILEGED`);
  - the client (or its launching terminal) has **Full Disk Access** granted in
    System Settings → Privacy — a TCC grant independent of SIP (else
    `ERR_NOT_PERMITTED`);
  - a **bare command-line daemon** needs `csrutil disable` **only**; an
    Xcode-built `.systemextension` additionally needs AMFI off
    (`nvram boot-args="amfi_get_out_of_my_way=0x1"`) + `systemextensionsctl
developer on` — so for local dev the **standalone root daemon is strictly
    simpler**. A plain `AUTH_EXEC` observer uses the **public** entitlement above,
    not the private `com.apple.private.endpoint-security.client` (that one would
    need AMFI-off to self-grant).

  Caveats: **not runnable in ordinary CI** (SIP/AMFI/boot-args are machine-global
  and need a Recovery reboot — use a dedicated pre-provisioned SIP-off runner/VM);
  Apple-Silicon needs **Reduced/Permissive Security** (Startup Security Utility /
  `bputil`) before `csrutil disable` or `nvram boot-args` will stick; Apple DTS
  advises doing all ES testing **in a VM or on victim hardware**, never a machine
  you care about; and the sysex-needs-AMFI-off behaviour has drifted across macOS
  releases, so re-verify on the target build. (Sources: Apple DTS forum threads
  123546, 125048, 129222, 133222; Apple `es_new_client` result-enum docs; Omar
  Ikram's canonical self-signed/SIP-off ES demo gist; Objective-See /
  Patrick Wardle ES writeups for the AMFI/private-entitlement specifics.) This is
  the **recommended way to prototype and iterate on the Tier 3 observer** while the
  production entitlement request is in Apple's queue.

  **Where to run it — a Tart VM works, no dedicated hardware needed (researched
  2026-07-20).** The SIP-off host can be an **Apple-Silicon Tart /
  Virtualization.framework guest** (we already run one — `macos-tahoe-base`,
  macOS 26, arm64), so this needs no sacrificial physical Mac. A VF guest has its
  **own, independent** SIP / `csr-active-config` state (it does _not_ inherit the
  host's — the host's SIP can stay on), settable from the guest's own recoveryOS:
  `tart run <vm> --recovery` → Terminal → `csrutil disable` → reboot → `sudo nvram
  boot-args="amfi_get_out_of_my_way=0x1"` → `systemextensionsctl developer on`.
  A self-signed ES client and unsigned FSKit extensions are **userspace system
  extensions / daemons**, so the one hard VF limitation — loading unsigned **kernel
  extensions** (Apple: auxKC kexts "aren't supported on macOS VMs", FB17890643) —
  does **not** block them. (The x86 QEMU+OpenCore guest can also fully disable
  SIP/AMFI via its OpenCore `config.plist` NVRAM — `csr-active-config=FF0F0000` +
  `boot-args` — but it is TCG-slow on an Apple-Silicon host and is the wrong arch;
  use it only as a fallback on an x86 Linux/KVM box.) Sources: Cirrus Labs Tart
  Packer `recovery` builder param ("useful for disabling SIP automatically");
  khronokernel + steven-michaud AS-VM writeups (tested to macOS 26.0.1); Apple DTS
  "test ES in a VM". **Go/no-go still needs empirical confirmation on our macOS-26
  guest** (see §Outstanding): that after `csrutil disable`, a self-signed
  `es_new_client()` returns success (not `ERR_NOT_PERMITTED`) and the AMFI
  boot-arg survives a guest reboot.

- **Tier 4 — cross-process inject (for `get-task-allow` targets; works SIP-on).**
  The (c) mechanism. **Empirically re-validated (§Empirical validation):** the
  inject+execute primitive works with **SIP enabled and no private entitlement**;
  the only gate is the **target carrying `com.apple.security.get-task-allow`**.
  This makes it usable against agents **we** build+sign with `get-task-allow` on
  **stock SIP-on end-user Macs** — a real first-party path (wider than Tier 2, and
  without source integration), _not_ merely a SIP-off dev experiment as this doc
  previously stated. It still does **not** reach stock notarized third-party
  agents **as shipped** (they lack `get-task-allow` → `task_for_pid` denied). A
  **re-signed copy** can be reached: re-signing a third-party binary ad-hoc with
  `get-task-allow` is now **validated on real grok** (§Follow-up) — the copy runs
  and injects — **but only with hardened runtime dropped**; keeping hardened
  runtime lets `task_for_pid` succeed yet AMFI kills the child (signal 9) when the
  injected page executes. Caveat: only the primitive is proven so far; a full
  routing runtime on top of the inject is not yet built.

**Net shipped behavior:** the guard (Tier 1) + ACP fallback for unmodified
third-party agents; for **first-party** agents, either cooperative link (Tier 2)
or — now that the inject is validated SIP-on with only a `get-task-allow` target
(Tier 4) — cross-process inject of a routing runtime at spawn (no agent source
changes). Tier 3 (ES observe/deny) remains gated on the Apple ES entitlement.
This supersedes the older "Linux-only, ES observer is a future effort" note in
the parent spec's §macOS with a concrete, tiered plan.

## Mach-O DYLD-immunity sniffer (Tier 1 mechanism)

The Linux guard keys off `elf_sniff::is_ld_preload_immune` (no `PT_INTERP`). The
macOS equivalent parses the **Mach-O** header:

- magic `0xFEEDFACF` (`MH_MAGIC_64`) / `0xCFFAEDFE` (byte-swapped); fat binaries
  (`0xCAFEBABE`/`0xBEBAFECA`) are walked to the native slice;
- **immune iff there is no `LC_LOAD_DYLINKER` (0x0e)** load command → the kernel
  jumps straight to the entry point, dyld never runs, and
  `DYLD_INSERT_LIBRARIES` is inert (the exact static-binary case);
- additionally, a dynamic binary whose `MH_FLAGS` carry the hardened bit but
  **not** `allow-dyld-environment-variables` is treated as DYLD-injection-immune
  for our purposes (the loader ignores `DYLD_*`). A non-ELF/non-Mach-O or
  unparseable file is fail-safe **non-immune** (mirrors the ELF sniffer).

Wired into the same guard call sites as the ELF path (`start.rs`,
`static_supervise.rs`, `static_hybrid.rs`, `pty_running_agent.rs`), so an immune
macOS agent **fails loud** instead of silently leaking. See
`crates/ah-static-inject/src/macho_sniff.rs`.

## Acceptance

- **Tier 1 (now):** the Mach-O sniffer flags a real static / hardened macOS
  binary as immune and a normal dynamic binary as not-immune; the guard fires
  (loud fallback) for an immune agent on the macOS SSH-remote path. Native tests
  on Apple-Silicon.
- **Tier 2/3/4 (gated):** proven per the parent spec's acceptance on a real
  macOS agent, with the entitlement/SIP requirements documented — gated on the
  Apple ES entitlement (Tier 3) and a SIP-off host + private entitlement
  (Tier 4).

## Related

- [Static-Binary-Command-Interception.md](Static-Binary-Command-Interception.md)
  (§macOS), [Static-Binary-Command-Interception.milestones.org](../milestones/Static-Binary-Command-Interception.milestones.org)
  (milestone **M8: SBI-macOS**).
- [SSH-Remote-Sessions.milestones.org](../milestones/SSH-Remote-Sessions.milestones.org)
  (M5 macOS remote-target parity; M13 macOS guest-VM cell).
- MCR (prior art, host-verified): `~/m/dev/codetracer-specs/Recording-Backends/
Multi-Core-Recorder/{MCR-macOS-Replay-Symmetry-Options.md,MCR-macOS-Stage0-Inject.md,
MCR-Stage0-macOS-Audit.md}`.
