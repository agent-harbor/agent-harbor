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

NOT vendored (out of SBI-H1 scope, and/or not freestanding):

- The INT3 syscall-site patcher + SIGTRAP replay + clone-continuation +
  vDSO-patch + atomic-window classifier + JIT-range primitives from the same
  emit block. Those pull in `<dlfcn.h>`/`<link.h>`/`<ucontext.h>`/`<sys/auxv.h>`
  and (for the INT3 path) `dlsym`/`dl_iterate_phdr`.
- `codetracer-native-recorder`'s `program_syscall_scan.c` INT3 scanner (Apache-2.0):
  it is heavily coupled to MCR recording internals (`ctRecordOsEvent`, Go FS-swap,
  sigaction-interception) AND depends on the `stackable_linux_*` primitives anyway,
  so it was NOT the cleanest wrap. See the SBI-H1 report for the full rationale.
