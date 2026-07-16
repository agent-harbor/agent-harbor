/* h1_freestanding.c — minimal libc replacements for the injected H1 shim.
 *
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The H1 shim `.so` (h1_installer.c + stackable_linux_bodypatch.c) is injected
 * into a libc-less static-pie / Go target, so — like the SBI-M1 static shim —
 * it must have ZERO undefined dynamic symbols. The vendored body-patch C refers
 * to `memcpy` and `sysconf`; provide freestanding definitions here so the shim
 * links `-nostdlib` with nothing undefined.
 *
 * This file is ONLY compiled into the injected shim `.so` (at test/build time),
 * never into the host `ah-static-inject` rlib (which links against libc and
 * gets the real symbols).
 */

#include <stddef.h>

/* The only sysconf name the vendored code queries is _SC_PAGESIZE; every use
 * already falls back to 4096 when the return is <= 0, and 4096 is correct on
 * x86_64-linux. Returning 4096 keeps the transactional patch page math exact. */
long sysconf(int name) {
  (void)name;
  return 4096;
}

/* Simple byte copy. `-nostdlib` still lets the compiler synthesise memcpy
 * calls (e.g. for struct assignments / small copies); provide our own so the
 * shim carries no undefined symbol. */
void *memcpy(void *dst, const void *src, size_t n) {
  unsigned char *d = (unsigned char *)dst;
  const unsigned char *s = (const unsigned char *)src;
  for (size_t i = 0; i < n; i++) d[i] = s[i];
  return dst;
}

/* memset likewise, in case the compiler synthesises it for zero-init. */
void *memset(void *dst, int c, size_t n) {
  unsigned char *d = (unsigned char *)dst;
  for (size_t i = 0; i < n; i++) d[i] = (unsigned char)c;
  return dst;
}

#if defined(__aarch64__)
/* Freestanding `__clear_cache` for the aarch64 hybrid shim (SBI-A5a). AArch64
 * is not I/D coherent, so the vendored A64 body-patch primitives + the emitted
 * hook stub call `__builtin___clear_cache`, which GCC/clang lower to a libgcc
 * `__clear_cache(begin,end)` helper. Under `-nostdlib` that helper is absent, so
 * provide the standard implementation here (reads CTR_EL0 for the cache-line
 * sizes, cleans the D-cache to PoU, invalidates the I-cache). Only compiled for
 * the aarch64 shim; on x86_64 (I/D coherent) nothing references it. */
#include <stdint.h>
void __clear_cache(void *start, void *end);
void __clear_cache(void *start, void *end) {
  uint64_t ctr;
  __asm__ volatile("mrs %0, ctr_el0" : "=r"(ctr));
  uintptr_t dsize = (uintptr_t)4 << ((ctr >> 16) & 0xF); /* D min line, bytes */
  uintptr_t isize = (uintptr_t)4 << (ctr & 0xF);         /* I min line, bytes */
  uintptr_t s = (uintptr_t)start;
  uintptr_t e = (uintptr_t)end;

  uintptr_t addr = s & ~(dsize - 1);
  for (; addr < e; addr += dsize)
    __asm__ volatile("dc cvau, %0" : : "r"(addr) : "memory");
  __asm__ volatile("dsb ish" : : : "memory");

  addr = s & ~(isize - 1);
  for (; addr < e; addr += isize)
    __asm__ volatile("ic ivau, %0" : : "r"(addr) : "memory");
  __asm__ volatile("dsb ish" : : : "memory");
  __asm__ volatile("isb" : : : "memory");
}
#endif
