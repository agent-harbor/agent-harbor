---
title: Static-Binary Command Interception — macOS strategy
status: Strategy chosen (tiered); Tier-1 guard implementable now, Tiers 2-4 gated
last_updated: 2026-07-15
---

<!-- cspell:ignore ptrace seccomp EXC dyld DYLD interpose fishhook entitlement notarize notarizable amfi SIP posix mach vm thread pid gettask debugserver Mach-O dylib LC dylinker DYLINKER MH svc -->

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
MCR-Stage0-macOS-Audit.md}`), which host-verified every claim below on
Apple-Silicon macOS 26.

## The three candidate mechanisms (host-verified constraints)

| Mechanism                                                                                                             | Entitlements                                                                            | SIP       | Works on unmodified **hardened/notarized** third-party agent? | Can **rewrite** an exec?                 |
| --------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- | --------- | ------------------------------------------------------------- | ---------------------------------------- |
| **(a) Cooperative compile-time link**                                                                                 | none                                                                                    | on or off | only if we (re)build the agent                                | yes (full)                               |
| **(b) EndpointSecurity `AUTH_EXEC` observer**                                                                         | `com.apple.developer.endpoint-security.client` (Apple-granted provisioning entitlement) | on        | yes (observe)                                                 | **no** — observe / allow / **deny** only |
| **(c) Cross-process inject** (`posix_spawn(START_SUSPENDED)` + `task_for_pid` + `mach_vm_write` + `thread_set_state`) | `com.apple.security.cs.debugger` **+ the private `com.apple.private.thread-set-state`** | **off**   | **no** (needs target `get-task-allow`)                        | yes (full)                               |

Key host-verified facts (MCR audit §3):

- **(c) is not shippable.** The PC-hijack requires the **private**
  `com.apple.private.thread-set-state`; without it macOS 26 fires a fatal
  `EXC_GUARD` that kills the _caller_ even with `cs.debugger` + SIP-off. That
  entitlement is `com.apple.private.*` (Apple's `debugserver` carries it) →
  **un-notarizable / un-shippable**. It also needs the _target_ to carry
  `com.apple.security.get-task-allow`, which release/notarized third-party apps
  lack ("permanently out of scope for injection"). Injected PCs must also be
  PAC-re-signed. → dev/CI-only, for **our own** `get-task-allow` builds on a
  SIP-off host.
- **`DYLD_INSERT_LIBRARIES` interposition is silently defeated** on the target
  class we care about: SIP strips `DYLD_*` for platform binaries; the **hardened
  runtime ignores `DYLD_*`** unless the target carries
  `com.apple.security.cs.allow-dyld-environment-variables`; **library
  validation** rejects a differently-signed inserted dylib unless the host
  carries `com.apple.security.cs.disable-library-validation`. And a **static**
  Mach-O (no `LC_LOAD_DYLINKER`) never runs dyld at all. This is the macOS
  analogue of "LD_PRELOAD is structurally ineffective."
- **`mach_vm_remap` body-patch of shared-cache stubs is blocked** (the shared
  region is `max_protection = R`; cross-process `mach_vm_protect` to add W/X
  returns `KERN_PROTECTION_FAILURE`). It works only on a target's **own**
  (non-shared-cache) image text, and only under the (c) entitlement/SIP regime.
- **(a) is the only zero-entitlement, ship-anywhere, full-rewrite path**, but by
  definition it is not "unmodified" — it needs build-time integration, so it
  applies to agents **we** build, not stock third-party binaries.
- **(b) is the only posture shippable to SIP-on end users against binaries we do
  not own** — but EndpointSecurity can only observe / allow / **deny** an
  `AUTH_EXEC`; it **cannot rewrite** the argv. It needs the Apple-granted
  `com.apple.developer.endpoint-security.client` provisioning entitlement and a
  system-extension host.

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
- **Tier 4 — cross-process inject (dev/CI only, SIP-off).** The (c) mechanism,
  usable only against our own `get-task-allow` builds on a SIP-off host with the
  private entitlement. Useful for local determinism experiments; **never
  shipped**.

**Net shipped behavior:** the guard (Tier 1) + ACP fallback for unmodified
agents, cooperative link (Tier 2) for first-party agents. Tiers 3-4 are gated
and documented honestly. This supersedes the older "Linux-only, ES observer is a
future effort" note in the parent spec's §macOS with a concrete, tiered plan.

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
  (§macOS), [Static-Binary-Command-Interception.milestones.org](Static-Binary-Command-Interception.milestones.org)
  (milestone **M8: SBI-macOS**).
- [SSH-Remote-Sessions.milestones.org](SSH-Remote-Sessions.milestones.org)
  (M5 macOS remote-target parity; M13 macOS guest-VM cell).
- MCR (prior art, host-verified): `~/m/dev/codetracer-specs/Recording-Backends/
Multi-Core-Recorder/{MCR-macOS-Replay-Symmetry-Options.md,MCR-macOS-Stage0-Inject.md,
MCR-Stage0-macOS-Audit.md}`.
