---
title: Static-Binary Command Interception (ptrace bootstrap for LD_PRELOAD-immune agents)
status: Implemented (Linux x86_64) — grok-native GREEN
last_updated: 2026-07-10
---

<!-- cspell:ignore ptrace seccomp preload cdylib PT_INTERP DT_NEEDED execve posix_spawn statically vfork TPOFF arch_prctl procfs libc musl ctor initarray relro rt0 goroutine svc EndpointSecurity dyld interpose fishhook amfi entitlement notarize -->

# Static-Binary Command Interception

## Problem

Agent Harbor's SSH-remote (in-place) sessions route a coding agent's declared
tool commands to a remote host by injecting the command-trace shim
(`crates/ah-command-trace-shim`, a `cdylib`) via `LD_PRELOAD`. The shim interposes
`execve`/`posix_spawn`/`connect` and rewrites the agent's tool-exec into
`ah agent record --passthrough …` routed to the remote command-exec daemon.

`LD_PRELOAD` only works if the target has a `PT_INTERP` (a dynamic linker) that
honours the environment. It is **structurally ineffective** for:

- **static-pie / statically-linked** binaries — the kernel jumps straight to the
  binary's `_start`; `ld.so` never runs, so the preloaded `.so` is never loaded;
- **Go** binaries — static by default, issue raw `svc`/`syscall` instructions
  without routing through libc symbols;
- SUID / hardened binaries that strip the preload environment.

Our concrete blocker is the **grok** CLI: `file …/libexec/grok/grok` →
`static-pie linked`. The shim cannot load into grok, so grok's own exec of its
shell tool is never interposed and its filesystem write (a `printf > file` shell
builtin inside the shell grok execs) lands locally. See
[Third-Party-Agents/Grok.md](Third-Party-Agents/Grok.md#known-limitations).
grok is green over ACP; this spec is about closing the **native-TUI** path.

## Prior art (validated elsewhere)

The static/Go interception problem is solved in **codetracer's MCR**
(Multi-Core-Recorder), reviewed 2026-07-09. Reference implementations (Metacraft
Labs, `~/m/dev`, not vendored here):

- **ptrace suspended-start bootstrap** — the recorder becomes the parent/tracer,
  `fork`s, the child does `PTRACE_TRACEME`+`execve`, and the parent injects a
  **zero-`DT_NEEDED` self-contained runtime** via `/proc/<pid>/mem` and runs its
  constructor by driving `RIP` to `DT_INIT_ARRAY` under an `INT3` trap, then
  detaches. (`codetracer-native-recorder/ct_cli/.../static_inject*`.)
- The injected runtime cannot depend on the libc it interposes, so it carries its
  own raw-syscall stubs, a bump allocator (no `malloc`), futex-based sync (no
  `pthread`), initial-exec TLS (no `__tls_get_addr`), and a `/proc/self/maps`
  walker (no `dl_iterate_phdr`). (`ct_interpose/.../static_shim/`.)
- Optional fallbacks: **seccomp-BPF with a PC-range allowlist**
  (`SECCOMP_RET_USER_NOTIF` or `SECCOMP_RET_TRAP`→`SIGSYS`-in-thread), and
  **`program_syscall_scan`** (INT3-patch every `0f 05` in the target's `.text`,
  the most Go-hardened variant). These catch raw syscalls when in-image hooks
  cannot.

`nim-stackable-hooks` is a Nim port of our own `crates/stackable-hooks` and
extracts the reusable raw-syscall / trampoline / `0f 05` scanner primitives.

## Approach (this spec — Linux)

Adopt the **ptrace suspended-start bootstrap** because it preserves our entire
passthrough architecture: only the _loading mechanism_ changes; once the shim's
constructor runs inside grok, the existing `execve`/`posix_spawn` rewrite and
allowlist logic run unchanged.

```
ah (parent/tracer)
  ├─ fork()
  │    └─ child: ptrace(PTRACE_TRACEME); personality(ADDR_NO_RANDOMIZE); execve(grok)
  ├─ waitpid() → post-exec SIGTRAP (grok stopped at entry, no user code run)
  ├─ inject static shim: mmap(RW) via ptrace syscall-injection → copy PT_LOAD
  │    segments via /proc/<pid>/mem → apply relocations → set up initial-exec TLS
  ├─ run DT_INIT_ARRAY[0] (INT3 landing trap) → shim ctor = same bootstrap
  │    handshake as the LD_PRELOAD path (env-configured sockets, allowlist)
  └─ restore regs; PTRACE_DETACH → grok resumes at its real entry point
```

The injected shim is a **new build variant** of `ah-command-trace-shim` with
**zero `DT_NEEDED`** (own raw-syscall stubs / allocator / sync / TLS / maps
walker), so it does not depend on grok's (absent) libc. Grok's provider MITM
already works via `HTTP(S)_PROXY`; this spec does not change that.

### Interception surface for grok — why symbol hooking is not enough

For grok we need to catch grok's **exec of its shell tool** (grok runs
`run_terminal_command` by exec'ing a shell that runs the compound
`printf … > marker; …; cat marker`) and rewrite it to route the whole `sh -c '…'`
(builtin write included) to the remote command-exec daemon.

**Critical correction (2026-07-09):** the LD*PRELOAD shim catches `execve` by
**symbol interposition** (overriding the PLT entry) — but a \_static* binary has no
PLT and issues `execve` as a **raw syscall** from its in-image static libc.
Injecting our runtime (SBI-M1..M3) makes our _code_ resident, but it does **not**
by itself let us catch grok's `execve`: there is no symbol to interpose. Catching a
static binary's syscalls requires one of:

- **(a) external ptrace execve-supervisor** — `ah` stays attached as tracer
  (`PTRACE_O_TRACEEXEC` / `PTRACE_SYSCALL`), stops grok at each `execve`/`execveat`,
  and rewrites the tracee registers/memory to point at
  `ah agent record --passthrough -- <argv>`. proot/gVisor-style. Survives grok's own
  exec cleanly (tracer stays attached); rewriting args is native to ptrace. Does
  **not** actually require the injected shim for the exec-redirect case, though the
  shim remains the general substrate for in-process needs.
- **(b) in-process seccomp `SIGSYS` handler** — the injected shim installs a
  seccomp-BPF filter (`SECCOMP_RET_TRAP`, PC-range allowlist so the shim's own
  syscalls run free) plus a `SIGSYS` handler that catches `execve` and re-issues the
  rewritten exec. Matches the "inject static shim" model, but must solve
  **seccomp-filter inheritance across the rewritten exec** (the filter survives
  `execve`, but the handler does not — so the rewritten `ah agent record` child would
  trap with no handler and die unless the filter allowlists it) and PC-range
  bookkeeping. This is the MCR `program_syscall_scan` / seccomp territory.

Either way, the **syscall-trapping layer is on grok's critical path**, not optional.
Raw file-mutating syscalls grok issues _without_ a shell remain out of v1 scope
(they are caught for free by mechanism (a)/(b) once the exec is routed to a shell on
the remote).

### Alternative evaluated (2026-07-10): inject shim + in-process body-patch + detach

A third mechanism was prototyped: ptrace-inject the shim (SBI-M1..M3), then have it
**body-patch the target's own `execve` prologue** in-process (a ptrace-injected `.so`
is not dynamically linked, so PLT/symbol interposition is unavailable — only
body-patching or syscall-site scanning can hook the target's own calls), then
**`PTRACE_DETACH`** so there is no persistent tracer. Its appeal: no per-syscall
tracer overhead, and — by patching more sites — the in-process file-syscall /
`connect` / sudo interposition the exec-supervisor lacks (full parity with the
LD_PRELOAD path).

**Findings (proven on a static-pie musl fixture == grok's exact ELF class):** the
mechanism works end-to-end — body-patch (`movabs r11,hook; jmp r11`, 13 bytes) +
detach redirected `execve` in-process with no tracer attached. **But the real grok
binary is stripped** (Rust/musl static-pie, no `.symtab`), so the clean
symbol-locate path is unavailable; grok is patchable only via **signature /
syscall-site scanning** (its musl `execve` stub `b8 3b 00 00 00 0f 05` is globally
unique — 1 hit at `0x6bb84a0`, safe 13-byte window). That uniqueness is a fragile
property (breaks under future inlining / LTO / a second execve site), and full
file/`connect` parity would mean patching **hundreds** of inlined musl syscall sites
(1553 `0f 05` in `.text`) versus the supervisor's single kernel-boundary choke point.

**Decision:** keep the external ptrace exec-supervisor (mechanism (a)) as grok's
shipped, linkage-agnostic mechanism. The inject+body-patch path is a proven,
viable **augmentation** — pursued in the hybrid design below.

### Hybrid mode (adopted direction): body-patch primary + kernel-boundary backstop

The body-patch fragility (missed sites on stripped/inlined binaries) and the
supervisor's per-syscall overhead are **complementary weaknesses** — so combine
them. **Body-patch is the primary** fast path (near-zero overhead, full in-process
context → the file/`connect`/sudo/agentfs interposition the exec-supervisor lacks);
a **kernel-boundary trap is the backstop** that catches whatever the scan missed. You
only pay the backstop's cost on missed sites, so the common path never traps.

Mechanism:

1. **Inject** the shim (SBI-M1..M3).
2. **Scan + body-patch** all reachable `0f 05` syscall sites in the target's `.text`
   (classify by the preceding `mov eax, <nr>`; patch each prologue/site with a jump
   to a per-nr hook; build an instruction-aware **trampoline** to re-issue the
   original via an allowlisted PC). Primary interception, in-process.
3. **Arm a seccomp-BPF backstop** with a **PC-range allowlist** (shim code +
   trampolines/re-issue stubs → `RET_ALLOW`). Any _other_ (missed) syscall is routed
   by syscall **nr**:
   - non-exec (openat/connect/…) → **`RET_TRAP` → in-process `SIGSYS` handler** (no
     address-space replacement, so no handler-reset problem);
   - `execve`/`execveat` → **thin external notifier** (`seccomp` →
     `PTRACE_EVENT_SECCOMP` / `SECCOMP_RET_USER_NOTIF`) woken _only_ on a missed exec
     (the `execve` stub is a single unique site the scan reliably hits, so this
     essentially never fires — it exists purely for version-drift robustness). This
     is required because a rewritten `execve` resets the in-process `SIGSYS` handler
     (the failure mode proven in the SBI-M4a spike).
4. **Detach** the bootstrap tracer once patched + armed. Common path runs patched
   with no tracer; only the (rare) missed tail wakes the thin notifier.

Advantages over the shipped exec-supervisor: near-zero steady-state overhead (no
`PTRACE_SYSCALL` on every syscall), and full in-process interposition parity
(agentfs file syscalls, `connect`-redirect, sudo-broker) for static agents.

> **Status (2026-07-10): SBI-H1..H5 implemented on x86_64-linux.** The exec route
> (H2) and the non-exec file/`connect`/sudo in-process policies (H5) are proven on
> static-pie musl fixtures; the shipped `ExecSupervisor` / `ah agent static-supervise`
> / default `static-syscall-interception-method` (`AH_STATIC_SYSCALL_INTERCEPTION_METHOD`)
>
> - dynamic-agent paths are unchanged. H5's non-exec
>   interposition is a per-patched-site capability (see the H5 milestone below for the
>   honest grok-applicability + multithreaded-backstop notes).

Milestones:

- **SBI-H1 — scanner + body-patcher + trampoline** (in the injected shim): scan
  `.text` for `0f 05`, classify by nr, patch, and re-issue via an allowlisted
  trampoline. Prove in-process capture of `execve` + `openat` on a static-pie musl
  fixture. (nim-stackable-hooks `linux_raw_syscalls.nim` has the reusable absolute-
  jump patch + instruction-aware trampoline + `0f 05` scanner primitives.)
- **SBI-H2 — dispatcher/policy:** route captured syscalls (execve → allowlist
  match + `ah agent record --passthrough` rewrite; file/`connect`/sudo →
  interposition), reusing the existing shim logic in-process.
- **SBI-H3 — seccomp PC-range backstop:** arm the filter (allowlist shim+trampoline
  PCs), in-process `SIGSYS` handler for non-exec, thin seccomp→ptrace/USER_NOTIF
  notifier for exec. Prove it catches a deliberately-unpatched site.
- **SBI-H4 — wire into `ah` launch + detach:** replace/augment the supervisor for
  static agents with inject→patch→arm→detach; re-green grok-native via the hybrid;
  full regression; measure steady-state overhead vs the supervisor.
- **SBI-H5 — in-process parity (DONE, x86_64-linux):** extend to file/`connect`/sudo
  interposition (the payoff the exec-only supervisor cannot provide). Delivered as
  in-tracee, libc-free (raw-syscall) policies applied at the SAME body-patched
  syscall sites the H2 exec policy uses — the patch IS the interception:
  - **`ah_h5_file_policy`** — a body-patched file-MUTATING syscall
    (`openat` with `O_WRONLY`/`O_RDWR`/`O_CREAT`, `unlinkat`, `mkdirat`,
    `renameat`/`renameat2`) whose target path is under an env-configured interpose
    PREFIX (`AH_H5_FS_INTERPOSE_PREFIX`) is REDIRECTED: the op is forwarded to a
    remote-FS / AgentFS interpose socket (`AH_H5_FS_INTERPOSE_SOCKET`, mirroring how
    the agentfs-interpose-shim forwards an `FsRequest`) and the LOCAL syscall is
    SKIPPED (a synthetic success rc is returned; `openat` returns an fd on
    `/dev/null` so the caller's follow-on `write` is harmless). A non-matching path
    passes through to the local FS.
  - **`ah_h5_connect_policy`** — a body-patched `connect(2)` to a redirect-matched
    AF_INET destination has its sockaddr REWRITTEN IN PLACE to a local MITM address
    (`AH_H5_CONNECT_REDIRECT="FROMIP:PORT=TOIP:PORT"`, mirroring the shim's
    `net_redirect`); the passthrough then re-issues `connect` to the new address.
  - **sudo/elevation** — folded into `ah_h2_exec_policy`: an `execve` of an elevation
    binary (basename `sudo`) is rewritten to the broker-client form
    `<broker> client <argv[1..]>` with an `AH_SUDO_INTERCEPT_SKIP=1` guard, mirroring
    the shim's `SudoInterceptConfig::rewrite` (gated on `AH_SUDO_INTERCEPT` +
    `AH_SUDO_SOCKET` + `AH_SUDO_BROKER_CLIENT`).

  The non-exec hook stub carries a return-value protocol (`struct ah_h5_ctl {skip; rc}`
  in SysV `rax:rdx`) so the policy can choose PASSTHROUGH or SKIP-with-synthetic-rc;
  env is read from `/proc/self/environ` (non-exec syscalls carry no `envp`), all raw
  syscall so the shim stays **zero-`DT_NEEDED`**. Proven on static-pie musl fixtures in
  `crates/ah-static-inject/tests/hybrid_h5_interpose.rs` (file write redirected to a
  mock interpose server + local passthrough; `connect` redirected to a mock local
  listener; `sudo` rewritten to a mock broker + fail-safe off). All prior H1–H4c
  fixtures + grok cells stay green.

  **Honest grok-applicability note.** For the SSH-remote command-routing use case,
  non-exec in-process interposition is **NOT on grok's critical path**: grok's FS
  mutations go through its routed SHELL tool (already handled by **exec** routing),
  its provider MITM uses `HTTP(S)_PROXY` (not `connect`-redirect), and it does not
  `sudo`. H5 exists to give the `--agentfs` overlay / `connect`-redirect / sudo-broker
  **parity** to static agents that DO need them.

  **Multithreaded-backstop limitation.** Non-exec interposition relies on the PATCH
  catching the site. The seccomp `RET_TRAP`→in-process `SIGSYS` backstop that would
  catch a MISSED non-exec site is **not** installed in production `want_notif` mode
  (it crashes multithreaded runtimes like grok — the H4c finding), so a missed
  non-exec site is `RET_ALLOW` (runs locally). Non-exec parity is therefore a
  per-patched-site capability; `USER_NOTIF`-for-non-exec is a future option.

## macOS

**No transparent parity exists**, and none of the reference projects ship one.
macOS has no `PTRACE_SYSCALL`-style pre-syscall stop, no seccomp, and no
`EXC_SYSCALL`; interception there is dyld-symbol-level (`__DATA,__interpose` /
fishhook / `mach_vm_remap` body-patch), which a static or non-symbol-routed `svc`
bypasses. Cross-process injection of an _unmodified_ binary
(`posix_spawn(START_SUSPENDED)` + `task_for_pid` + `mach_vm_write` +
`thread_set_state`) exists but requires the **private, un-shippable**
`com.apple.private.thread-set-state` entitlement plus SIP-off plus the target
carrying `get-task-allow` — so it does not apply to stock hardened agents. The
endorsed macOS options are **cooperative compile-time linking** (needs build
control we lack for third-party agents) or the higher-level **EndpointSecurity**
`AUTH_EXEC` events (observe/allow/deny, but cannot _rewrite_ an exec).

**Decision:** static-binary command interception is a **Linux-only** capability.
On macOS, LD_PRELOAD-immune agents remain limited (documented per-agent under
Known Limitations); a future EndpointSecurity-based observer is a separate effort.

## Constraints & risks

- **Permissions:** `PTRACE_TRACEME` works when `ah` is the parent (we already
  launch the agent). `process_vm_writev` / `/proc/<pid>/mem` writes need
  `CAP_SYS_PTRACE` or a permissive `yama/ptrace_scope`; in hardened containers
  this **must fail loudly** (fall back to ACP for that agent, not silently local).
- **Composition:** ptrace-tracing the agent must coexist with our PTY spawn and
  the existing shim env. The tracer loop must not deadlock the agent's own
  `wait`/`clone`/`vfork`. `posix_spawn` internally is `clone`+`execve`. NOTE: unlike
  a dynamically-linked target, the shim cannot symbol-hook a static binary's
  `execve` — catching it needs a syscall-level trap (see "Interception surface for
  grok"), so the interception mechanism (ptrace-supervisor or in-process seccomp) is
  chosen in SBI-M4a below.
- **No-libc discipline:** the static shim variant must be verified `0 DT_NEEDED`,
  `0` undefined dynsyms, in CI (the single most error-prone constraint).
- **ASLR:** `personality(ADDR_NO_RANDOMIZE)` for deterministic injection.

## Milestone plan

> **Status (2026-07-10): SBI-M1..M5 implemented on x86_64-Linux; grok-native GREEN.**
> The SBI-M4a comparison chose the **external ptrace execve-supervisor** over the
> in-process seccomp `SIGSYS` handler (seccomp's filter-inherited/handler-reset
> asymmetry kills or infinitely re-traps the rewritten `ah agent record` child). So
> the shipped grok fix uses the supervisor (`ah agent static-supervise`), and the
> injected static-shim substrate (SBI-M1..M3) is **retained as the general
> in-process-hook capability** but is **not** on grok's path. Crates:
> `ah-static-inject` (driver, ELF loader, `ExecSupervisor`, `elf_sniff`),
> `ah-command-trace-shim-static` (the no-`DT_NEEDED` shim), and the
> `ah agent static-supervise` subcommand.

- **SBI-M1 — static shim variant.** Produce a `no_std`/no-`DT_NEEDED` build of the
  command-trace shim's hook logic: own raw-syscall stubs, bump allocator, futex
  sync, initial-exec TLS, `/proc/self/maps` walker. CI asserts `0 DT_NEEDED` / `0`
  undefined dynsyms. Reuse `crates/stackable-hooks` primitives where possible.
- **SBI-M2 — ptrace driver.** `fork`+`PTRACE_TRACEME`+`execve`, catch the
  post-exec `SIGTRAP`, syscall-injection (`mmap`), `/proc/<pid>/mem` read/write,
  register save/restore, `DT_INIT_ARRAY` INT3-trap ctor run, detach. Unit-tested
  against a trivial static hello that records "ctor ran".
- **SBI-M3 — static ELF loader.** Parse the shim `.so`'s `PT_LOAD`/`PT_TLS`/
  `DT_*`, apply `R_X86_64_RELATIVE/GLOB_DAT/JUMP_SLOT/64/TPOFF64`, lay out TLS.
- **SBI-M4a — syscall-interception layer (ON grok's critical path).** Catch a
  static target's `execve`/`execveat` and rewrite it to
  `ah agent record --passthrough -- <argv>`. Choose ONE mechanism (decision
  pending): **(a) external ptrace execve-supervisor** — `ah` stays attached
  (`PTRACE_O_TRACEEXEC`), rewrites tracee regs/argv at the exec stop; or **(b)
  in-process seccomp `SIGSYS` handler** installed by the injected shim, solving
  filter-inheritance-across-the-rewritten-exec. Proven by trapping+rewriting an
  `execve` in a static test target so it runs the substituted program.
- **SBI-M4b — wire into `ah` launch.** When the agent binary is detected
  LD_PRELOAD-immune (no `PT_INTERP` / static-pie), route its launch through the
  chosen mechanism instead of `LD_PRELOAD`; otherwise unchanged. Loud fallback to
  ACP when ptrace permission is denied.
- **SBI-M5 — green grok-native.** Un-`#[ignore]`
  `remote_agent_matrix_grok_native_tui_lands_on_real_remote_fs`; the marker +
  daemon nonce land on the real remote FS; no regression to any other cell.
- **SBI-M6 (optional) — raw file-syscall interposition.** Extend the trap to raw
  file-mutating syscalls (`openat`/`unlinkat`/…) for a future agent that mutates the
  FS without exec'ing a shell.

## Acceptance

`remote_agent_matrix_grok_native_tui_lands_on_real_remote_fs` is green on Linux
(marker on the real remote FS, loopback-only sockets, no local leak), with no
regression to the other native / ACP / mock-routing cells. The static shim variant
is CI-verified `0 DT_NEEDED`. macOS behaviour is documented, not regressed.

## Remaining work & aarch64 hand-off

The hybrid is complete and green on **x86_64-Linux**. Three follow-ups are deferred;
this section is the single authoritative record (superseding the scattered code
comments) and the hand-off brief for an agent running on **ARM64 hardware**.

### Deferred items (small, x86_64)

1. **Notifier-side redirect for missed `write`/`connect`.** The USER_NOTIF backstop
   fully rewrites a missed `execve` and redirects a missed `openat`; a missed
   `write`/`connect` is *observe + CONTINUE* (they act on an already-open
   handle/socket, so the in-`.text` body-patch remains their full-fidelity path).
   Pointers: `crates/ah-static-inject/src/notifier.rs` (~L26, L674, L714),
   `csrc/h1_installer.c` (~L569, L735). Full notifier rewrite for these classes is
   the remaining backstop work.
2. **Promote the raw-syscall layer into `crates/stackable-hooks`.** The shim's
   `raw_syscall` layer is duplicated because `crates/stackable-hooks` currently
   pulls in `libc`/`ctor` and is not `no_std`; promote once a second `no_std`
   consumer exists. Pointers: `crates/ah-command-trace-shim-static/src/raw_syscall.rs`
   (~L24), its `README.md` (~L42).
3. **aarch64 port** — see the checklist below (this is the item that requires ARM64
   hardware).

### aarch64 port — file-by-file hand-off checklist

Everything is **host-gated**: on a non-`x86_64` target the C compile is skipped
(`crates/ah-static-inject/build.rs` L45 gates on `target_arch == "x86_64"`), the
tests skip cleanly, and `StaticInjectError::PlatformUnsupported` is returned — so an
ARM64 agent adds A64 code paths **alongside** the x86_64 ones (cfg-gated) and must
keep the x86_64 build byte-identical and green. The x86_64 code is the reference
implementation for each piece:

| Concern | x86_64 today | aarch64 equivalent needed |
|---|---|---|
| Syscall instruction | `0f 05` (`syscall`) scanned/rejected | `d4 00 00 01` (`svc #0`); the `.text` scanner in `src/syscall_scan.rs` / `csrc/h1_installer.c` must match the A64 opcode (fixed 4-byte, so much simpler than x86 — no variable-length decode) |
| Syscall reg ABI | nr in `rax`; args `rdi rsi rdx r10 r8 r9`; ret `rax` | nr in `x8`; args `x0 x1 x2 x3 x4 x5`; ret `x0` — every in-tracee policy in `csrc/h1_installer.c` + `agentfs_fs_client.c` reads args from these |
| Instruction-length decoder + branch relocation | `csrc/stackable_linux_bodypatch.c` `decode_one_x86_64` + `relocate_window` (rel32/rel8) | A64 is fixed-width 4-byte; relocate `b`/`bl` (imm26 ±128 MB), `b.cond`/`cbz`/`tbz` (smaller ranges). (Reuse the upstream nim-stackable-hooks A64 primitives if/when they exist.) |
| Absolute-jump body-patch | `movabs r11, hook; jmp r11` (13 B) | `ldr x16, #8; br x16; .quad target` (16 B), or an ADRP/ADD+BR sequence |
| ptrace register access | `PTRACE_GETREGS`/`SETREGS` `user_regs_struct` (`src/driver.rs`, `exec_follow.rs`, notifier) | `PTRACE_GETREGSET` + `NT_PRSTATUS` iovec with the aarch64 `user_regs_struct` (pc/sp/regs[31]) |
| seccomp filter arch | `AUDIT_ARCH_X86_64` (`csrc/h3_backstop.c` L104) + `seccomp_data.instruction_pointer` PC-range | `AUDIT_ARCH_AARCH64`; same PC-range logic |
| `SIGSYS`/signal ucontext | fixed x86_64 `mcontext.gregs[]` byte offsets (`csrc/h3_backstop.c` ~L294) | aarch64 `mcontext_t` (`pc`, `regs[]`) offsets |
| INT3 / breakpoint trap | `0xCC` (`INT3`) landing trap (`driver.rs` `run_blob_with_trap`, elf_loader ctor) | `brk #0` (`d4 20 00 00`); trap delivery is `SIGTRAP` on both |
| ELF loader relocations | `R_X86_64_RELATIVE/GLOB_DAT/JUMP_SLOT/64/TPOFF64` (`src/elf_loader.rs`) | `R_AARCH64_RELATIVE/GLOB_DAT/JUMP_SLOT/ABS64/TLS_TPREL64` |
| Shim `raw_syscall`/`bodypatch` | inline `asm!("syscall")` / x86 opcodes | inline `asm!("svc #0")` / A64 opcodes (`ah-command-trace-shim-static`) |

Not arch-specific (already portable): the ELF sniffing (`elf_sniff.rs` — pure byte
parse), the SSZ `FsRequest`/allowlist wire clients, the exec-chain / bwrap follow
logic, and all the Rust orchestration.

### How to hand this off to an ARM64 agent

- **Where the work lives:** these repos on their branches (agent-harbor:
  `dev`/`ssh-commands`; the reusable A64 hooking primitives belong upstream in
  `metacraft-labs/nim-stackable-hooks` `dev`, mirroring the x86_64 ones this session
  landed). ARM64 infra already exists (an aarch64-linux portable daemon is bundled).
- **The brief:** point the agent at *this section* + the x86_64 reference file for
  each row above. Rule: add cfg(`target_arch = "aarch64"`) paths beside the x86_64
  ones; never regress the x86_64 build.
- **Acceptance on ARM64:** un-skip the `ah-static-inject` suite on aarch64 (the
  fixtures build with an aarch64 musl toolchain), prove the hybrid greens on a
  static-pie aarch64 fixture (inject → scan `svc` sites → patch → arm → detach →
  in-tracee route), and `just check-static-shim` stays `0 DT_NEEDED`. Then the
  `remote_agent_matrix` static-hybrid cells run on an ARM64 runner.
- **Sequence mirrors x86_64:** H1 (scanner+patch+trampoline) → H2 (route policy) →
  H3 (seccomp backstop) → H4 (wire+detach) on aarch64; F1/F2/F3 are wire-format and
  ptrace-register work, mostly arch-agnostic once GETREGSET lands.

## Related

- [SSH-Remote-Sessions.md](SSH-Remote-Sessions.md),
  [Proxy-Driven-Command-Routing.md](Proxy-Driven-Command-Routing.md)
- [Third-Party-Agents/Grok.md](Third-Party-Agents/Grok.md)
- MCR (prior art): `~/m/dev/codetracer-specs/Recording-Backends/Multi-Core-Recorder/`
  (`MCR-Multi-Mechanism-Hooking.milestones.org` §MR-M8; `MCR-Interception-Levels.md`;
  macOS: `MCR-macOS-Replay-Symmetry-Options.md`, `MCR-macOS-Stage0-Inject.md`).
