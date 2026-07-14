<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# ah-command-trace-shim-static (SBI-M1)

Zero-`DT_NEEDED`, `no_std`, no-libc build variant of the command-trace shim's
runtime **foundation**. This is milestone **SBI-M1** of
[`specs/Public/Static-Binary-Command-Interception.md`](../../specs/Public/Static-Binary-Command-Interception.md).

`LD_PRELOAD` cannot load `crates/ah-command-trace-shim` into static-pie / Go
binaries (no `PT_INTERP`, so `ld.so` never runs). The plan (SBI-M2+) is a
**ptrace suspended-start bootstrap** that injects a self-contained runtime via
`/proc/<pid>/mem` and drives its `DT_INIT_ARRAY` constructor. Such an injected
runtime cannot depend on the target's (possibly absent) libc — it must carry its
own syscall stubs, allocator, sync and maps walker.

This crate is that dependency-free substrate, **plus the proof** that it really
has zero C-runtime dependencies.

## What is here (all real, not stubbed)

| Piece                                        | Module               | Notes                                                                                                                                    |
| -------------------------------------------- | -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| Raw x86_64 syscall layer (`raw_syscall0..6`) | `src/raw_syscall.rs` | Inline `asm!("syscall")`, correct `r10` 4th-arg + `rcx`/`r11`/memory clobbers. Mirrors the Nim `stackable_linux_raw_syscall6` reference. |
| Bump allocator over an `mmap`'d arena        | `src/alloc.rs`       | 1 MiB anonymous arena via raw `mmap`; lock-free `compare_exchange` bump; no `malloc`, no free.                                           |
| Futex mutex                                  | `src/futex.rs`       | Drepper 3-state futex, `FUTEX_PRIVATE`; no `pthread`.                                                                                    |
| `/proc/self/maps` walker                     | `src/maps.rs`        | Raw `openat`/`read`/`close` + line parser; no `dl_iterate_phdr`.                                                                         |
| `.init_array` constructor                    | `src/lib.rs`         | Raw `write(2, "SBI ctor ran\n")` on load, then warms the substrate. This is the seam SBI-M2 drives via `INT3` at `DT_INIT_ARRAY`.        |

### Deferred with a clear TODO

- **initial-exec TLS** is intentionally **not** implemented in M1. The M1
  substrate needs no thread-local state, and hand-rolling a `.tdata`/`TPOFF64`
  layout with no libc TLS setup would balloon this milestone. SBI-M3 lays out
  the injected ELF's `PT_TLS` anyway, so TLS slots in there. See the module doc
  in `src/lib.rs`.

### Should the raw-syscall layer move into `stackable-hooks`?

Eventually, yes — but not yet. `crates/stackable-hooks` currently depends on
`libc` and `ctor` and is **not** `no_std`, so hoisting the syscall stubs there
today would contaminate this crate's zero-dependency build. Promote it once a
second `no_std` consumer exists (noted in `src/raw_syscall.rs`).

## Build

The zero-`DT_NEEDED` artifact is produced under `panic = "abort"` (the workspace
`[profile.release]`). A `no_std` crate cannot use an unwinding runtime, so
**always build in release**:

```sh
cargo build --release -p ah-command-trace-shim-static
# artifact: target/release/libah_command_trace_shim_static.so
```

Under the default unwinding dev/test profile the crate compiles a trivial
std-linked placeholder (via `cfg(panic = "abort")`) so `cargo check --workspace`
stays green; that placeholder is never the injected artifact.

`build.rs` strips the C runtime from the link (`-nostartfiles -nodefaultlibs
-nostdlib`, plus `-Wl,--no-undefined`) — that is what yields 0 `DT_NEEDED` and 0
undefined dynsyms.

## Verify (the point of M1)

```sh
# Full invariant check (builds release, asserts, runs the ctor-fires proof):
scripts/check-static-shim-invariants.sh

# Or via just (wired into `just ci-test`):
just check-static-shim
```

The check asserts:

1. `readelf -d` → **0** `DT_NEEDED`
2. `readelf --dyn-syms` → **0** undefined dynamic symbols (ignoring the
   mandatory index-0 null entry)
3. an `.init_array` constructor is present (the ptrace `DT_INIT_ARRAY` seam)
4. the ctor actually fires and emits `SBI ctor ran` via a raw `write(2)`, proven
   with `LD_PRELOAD=<so> true`

CI wiring: `just check-static-shim` runs inside `just ci-test`. It is
x86_64-linux only (skips cleanly elsewhere; aarch64 is a follow-up).

Manual ctor-fires proof:

```sh
LD_PRELOAD=$(pwd)/target/release/libah_command_trace_shim_static.so true
# -> prints: SBI ctor ran   (on stderr, from a raw write(2) syscall)
```

## Scope

M1 is **only** the dependency-free foundation + proof. No ptrace driver, no
`/proc/pid/mem` injection, no ELF loader, no seccomp, and no
`execve`/`posix_spawn` command-routing rewrite — those are SBI-M2..M6.
