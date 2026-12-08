<!-- cspell:ignore svc brk blr eret adr adrp cbz cbnz tbz tbnz pcrel movz imm aarch nostdlib DT NEEDED -->

# Vendored C primitives — SBI-H1 body-patch + instruction-aware trampoline

`stackable_linux_bodypatch.c` in this directory is a **vendored, verbatim
extraction** of the self-contained absolute-jump body-patch + instruction-aware
trampoline primitives from Metacraft Labs' `nim-stackable-hooks`.

## Provenance

- **Source repo:** `nim-stackable-hooks`
  (`https://github.com/metacraft-labs/nim-stackable-hooks`)
- **Source file:** `src/stackable_hooks/platform/linux_raw_syscalls.nim`
  — the C in the `{.emit: """ … """}` block (block spans source lines
  ~419–2276; the subset vendored here is the freestanding absolute-jump /
  trampoline / x86-64 length-decoder portion).
- **Source commit:** `1747fb5eb6ec14cc9cacd1274675f121f44f298f`
  (file last touched by `7c75c9020ddc68120a28b7f666711fa586a2395b`,
  2026-06-30).
- **C-ABI reference** (extern prototypes, used to cross-check the FFI surface):
  `tests/fixtures/linux_raw_syscalls_c_abi_smoke.c` in the same repo.

## License

`nim-stackable-hooks` is licensed **MIT** (see its `.nimble`:
`license = "MIT"`, author `Metacraft Labs`).

agent-harbor is licensed **AGPL-3.0-only** (Schelling Point Labs). MIT is a
permissive license that is one-way compatible into AGPL-3.0 — MIT-licensed code
may be included in an AGPL-3.0 combined work. The original MIT license terms
require preservation of the copyright/permission notice, which is reproduced
verbatim in the header of `stackable_linux_bodypatch.c` and here:

```
MIT License

Copyright (c) Metacraft Labs

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

> NOTE (license mismatch flagged per task rules): the vendored source's license
> (MIT) does **not** match agent-harbor's (AGPL-3.0-only) verbatim. Both are
> Metacraft Labs / Schelling Point Labs code and MIT→AGPL-3.0 inclusion is
> license-compatible, so the code is vendored with the original MIT notice
> preserved. This is called out explicitly rather than silently relabelled.

## What was vendored — and what was NOT

Vendored (the freestanding subset SBI-H1 needs):

- `stackable_linux_raw_syscall6` — inline `syscall` thunk.
- `stackable_linux_raw_mmap` / `stackable_linux_raw_mprotect` — raw mmap/mprotect.
- `stackable_linux_write_abs_jump` — the 14-byte `ff 25 00000000 <abs64>` jump.
- `stackable_linux_patch_absolute_jump_tx` — the transactional body-patch.
- `stackable_linux_decode_one_x86_64` — the x86-64 instruction length decoder
  (this is the instruction-aware relocation machinery the prior Rust attempt got
  stuck hand-deriving; it is reused verbatim, NOT re-derived).
- `stackable_linux_measure_relocatable_prefix` /
  `stackable_linux_measure_original_trampoline` /
  `stackable_linux_build_original_trampoline` — build the relocated
  original-instruction trampoline that re-issues the overwritten prologue and
  jumps back past the patch.
- The `stackable_linux_patch_result` / `stackable_linux_trampoline_result`
  structs + diagnostic/stage enums.

## SBI-H4c rel32 relocation (added extension)

`stackable_linux_bodypatch.c` carries a **SBI-H4c extension** (clearly delimited
in-file, NOT part of the verbatim vendor extraction): the decoder now DECODES
and the trampoline builder now RELOCATES relative control-flow instructions
(`e8`/`e9` call/jmp rel32, `0f 8x` jcc rel32, `eb`/`70..7f` short rel8) copied
into a trampoline / hook page. This was required because real grok's musl
`execve` stub is `mov eax,59; syscall; mov rdi,rax; call __syscall_ret`, so the
14-byte patch window spans a `call rel32` the original vendored decoder rejected
(diag 11 UNSUPPORTED_INSTRUCTION → patched=0).

- **Provenance:** the displacement-rebase arithmetic (`new_disp = old_disp +
(orig_addr - tramp_addr)`, algebraically the Detours `AdjustTarget` identity)
  and the `fits_int32` fit-check are copied from Metacraft Labs' MIT-licensed
  `nim-stackable-hooks/src/stackable_hooks/inline_hook/windows/rel32_fixup.c`
  (+ `.h`) — the same MIT→AGPL one-way-compatible inclusion as the rest of this
  file, with the MIT notice already preserved in the file header. The x86-64
  opcode classification (which byte is a relative branch and where its
  displacement sits) is the small subset of `rel32_fixup.c`'s `fixup_one_insn`
  that the syscall-stub tail needs; it is reproduced here rather than pulling in
  the full Windows-only `rel32_fixup.c`/`length_decoder.c` pair (which depend on
  `<windows.h>` for their thunk arena and are far larger than the freestanding
  subset SBI-H4c requires).
- **What is faithful:** on a ROUTED execve the hook execs away and the relocated
  tail is never reached; on a PASSTHROUGH the emitted hook stub replays the
  relocated tail, so the `call __syscall_ret` must reach musl's real
  `__syscall_ret` from the hook page — which the relocation guarantees and a
  musl-fixture passthrough test (`hybrid_scan_patch.rs
::h4c_call_rel32_passthrough_replays_correctly`) proves end-to-end.
- **Fail-loud:** a displacement that no longer fits (rel32 > ±2 GB, or a rel8
  target moved out of ±127) returns UNSUPPORTED_INSTRUCTION rather than emitting
  a silently-wrong branch.
- **Internal targets are refused:** the rebase preserves a branch's original
  target, which is right only for a target outside the patch window. A relative
  branch whose target lies inside the copied window
  `[orig_addr, orig_addr + window_len)` would jump back into bytes the body
  patch has overwritten, so the decoder refuses such a window with
  UNSUPPORTED_INSTRUCTION before any code is written, whether the branch points
  forward or backward and whatever its displacement width.

## SBI-A aarch64 sibling (`stackable_linux_bodypatch_aarch64.c`)

`stackable_linux_bodypatch_aarch64.c` is the AArch64 (A64) equivalent of
`stackable_linux_bodypatch.c`, vendored from the aarch64 emit block of
`nim-stackable-hooks/src/stackable_hooks/platform/linux_raw_syscalls_aarch64.nim`.

- **Source commit:** `171980881be3910fde4e320d5a2a503e7fd00045` (nim-stackable-hooks `dev`).
- **License — Apache-2.0 (NOT MIT).** nim-stackable-hooks switched its license
  from MIT to **Apache-2.0** in commit `decd740` ("license: switch to Apache-2.0
  in stackable-hooks"). The older `stackable_linux_bodypatch.c` above was
  extracted from a _pre-switch_ MIT commit (`1747fb5e…`) and correctly carries
  the MIT notice; this aarch64 file is taken from a _post-switch_ commit and is
  therefore **Apache-2.0**. Apache-2.0 is one-way compatible into AGPL-3.0-only
  (the Apache §4 attribution / NOTICE terms are satisfied by the file header +
  this note), exactly as MIT→AGPL is for the x86_64 file. Flagged explicitly per
  the task's license-provenance rule rather than silently relabelled.
- **Structural note:** upstream splits the two result-struct layouts + the four
  function prototypes into a sibling header
  (`linux_raw_syscalls_aarch64.h`) so the module and its consumers share one
  definition; this vendored copy **inlines** those declarations into the single
  `.c` so `build.rs` compiles it standalone. The function _bodies_ are
  byte-identical to upstream.

### What the A64 file provides — and the x86_64 → A64 substitutions

- `stackable_linux_aarch64_patch_absolute_jump_tx` — 16-byte body-patch
  (`ldr x16,#8; br x16; .quad target`) vs x86_64's 14-byte `ff 25 <abs64>`.
- `stackable_linux_aarch64_decode_one` — **fixed 4-byte** decoder (no
  variable-length walk); refuses the non-relocatable forms so a window never
  spans them: `svc`/`brk`/`hlt` (the `0f 05` analogue), `ret`/`br`/`blr`/`eret`,
  and PC-relative `adr`/`adrp`/`ldr (literal)`. It also refuses an instruction
  that writes `x16` (as its destination, the second register of a load pair,
  or a written-back base): the trampoline's jump-back loads its target into
  `x16` after the window runs, so a value the window left there for the code
  that follows would be lost.
- `stackable_linux_aarch64_relocate_window` — rebases the relocatable A64
  branches copied into a trampoline: `b`/`bl` (imm26), `b.cond`/`cbz`/`cbnz`
  (imm19), `tbz`/`tbnz` (imm14); fails loudly (UNSUPPORTED_INSTRUCTION) if a
  rebased target no longer fits its field — the A64 analogue of the x86_64
  rel32/rel8 fit-check. A branch whose target lies inside the copied window is
  refused the same way, as for x86_64.
- `stackable_linux_aarch64_measure_original_trampoline` /
  `…_build_original_trampoline` — measure/build the relocated
  original-instruction trampoline (mmap + memcpy + relocate + 16-byte jump-back);
  every code write is followed by `__builtin___clear_cache` (A64 is not I/D
  coherent, unlike x86).

The PC-relative refusal masks are the same ones proven in
`nim-stackable-hooks/src/stackable_hooks/platform/macos_bodypatch.nim`
(`stackable_bodypatch_insn_is_pcrel`), which is already AArch64-native.

Proven on real aarch64 hardware by `src/bodypatch_aarch64.rs`'s tests
(execute-on-HW abs-jump patch + relocated-`b` trampoline + decoder refusal +
relocation-arithmetic) and, upstream, by
`nim-stackable-hooks/tests/test_linux_raw_syscalls_aarch64.nim`.

NOT vendored (out of SBI-H1 scope, and/or not freestanding):

- The INT3 syscall-site patcher + SIGTRAP replay + clone-continuation +
  vDSO-patch + atomic-window classifier + JIT-range primitives from the same
  emit block. Those pull in `<dlfcn.h>`/`<link.h>`/`<ucontext.h>`/`<sys/auxv.h>`
  and (for the INT3 path) `dlsym`/`dl_iterate_phdr`.
- A native-code recorder's `program_syscall_scan.c` INT3 scanner (Apache-2.0):
  it is heavily coupled to MCR recording internals (`ctRecordOsEvent`, Go FS-swap,
  sigaction-interception) AND depends on the `stackable_linux_*` primitives anyway,
  so it was NOT the cleanest wrap. See the SBI-H1 report for the full rationale.
