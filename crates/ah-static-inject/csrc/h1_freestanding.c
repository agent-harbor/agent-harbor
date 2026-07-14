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
