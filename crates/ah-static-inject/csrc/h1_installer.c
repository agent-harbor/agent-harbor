/* h1_installer.c — SBI-H1 in-tracee installer (log + trampoline passthrough).
 *
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This is the small, agent-harbor-owned glue that DRIVES the vendored
 * nim-stackable-hooks primitives (see stackable_linux_bodypatch.c /
 * VENDORED.md). It is compiled position-independent and injected into the
 * tracee; the bootstrap tracer runs `ah_h1_install` at a chosen address under
 * an INT3 landing trap, then DETACHES. After detach the target runs patched
 * with no tracer attached.
 *
 * Model (per SBI-H1 "hook body = log + trampoline-passthrough"):
 *   - For each classified `(site, nr)` the driver hands us, we:
 *       1. build an instruction-aware trampoline over the site's prologue
 *          (vendored `stackable_linux_build_original_trampoline`), which
 *          re-issues the ORIGINAL `mov eax,nr; syscall` (relocated) and jumps
 *          back to `site + copied_len` in the target — i.e. transparent
 *          passthrough of the real syscall;
 *       2. emit a tiny per-site HOOK stub into an RX page: it writes
 *          "nr=<n> caught\n" to fd 2 via a raw syscall (the H1 "log"), then
 *          `jmp trampoline` (tail, so control returns into the target past the
 *          patch);
 *       3. body-patch the site with a 14-byte absolute jump to the hook
 *          (vendored `stackable_linux_patch_absolute_jump_tx`).
 *
 * Everything here uses raw syscalls only (write/mmap/mprotect via the vendored
 * raw_syscall6) so it is safe to run in a libc-less static-pie tracee.
 *
 * ABI with the driver: the driver writes an `struct ah_h1_request` (below) into
 * a scratch page and passes its address in the first arg register when it sets
 * RIP to `ah_h1_install`. `ah_h1_install` returns the number of sites
 * successfully patched (also stored into `req->patched_count`).
 */

#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>

/* From stackable_linux_bodypatch.c (vendored). */
extern long stackable_linux_raw_syscall6(long nr, long a1, long a2, long a3,
                                         long a4, long a5, long a6);

struct stackable_linux_patch_result {
  int diagnostic;
  int stage;
  int os_errno;
  int patch_live;
  int restore_captured;
  unsigned long target;
  unsigned long replacement;
  unsigned long patch_size;
  unsigned char original[14];
};
struct stackable_linux_trampoline_result {
  int diagnostic;
  int os_errno;
  unsigned long target;
  unsigned long entry;
  unsigned long copied_len;
  unsigned long min_patch_len;
  long unsupported_offset;
};
extern int stackable_linux_patch_absolute_jump_tx(
    void *target, void *replacement, int capture_restore,
    struct stackable_linux_patch_result *out);
extern int stackable_linux_build_original_trampoline(
    void *target, unsigned long min_patch_len, unsigned long max_scan,
    struct stackable_linux_trampoline_result *out);

#define AH_H1_MAX_SITES 64

struct ah_h1_site_req {
  unsigned long site_addr;   /* prologue start to patch (b8 <nr>) */
  long          nr;          /* syscall number (for the log message) */
};

struct ah_h1_request {
  unsigned int          site_count;
  unsigned int          patched_count;   /* out */
  long                  last_diagnostic;  /* out: last non-OK diag, or 0 */
  struct ah_h1_site_req sites[AH_H1_MAX_SITES];
};

/* Build "nr=<n> caught\n" into `buf` (cap >= 24); return length. */
static long ah_h1_fmt_nr(char *buf, long nr) {
  /* prefix */
  const char pfx[] = "nr=";
  long k = 0;
  for (const char *s = pfx; *s; ++s) buf[k++] = *s;
  /* decimal nr (nr >= 0 for our classified sites) */
  if (nr == 0) {
    buf[k++] = '0';
  } else {
    char tmp[20];
    long t = 0;
    unsigned long v = (unsigned long)nr;
    while (v) { tmp[t++] = (char)('0' + (v % 10)); v /= 10; }
    while (t) buf[k++] = tmp[--t];
  }
  const char sfx[] = " caught\n";
  for (const char *s = sfx; *s; ++s) buf[k++] = *s;
  return k;
}

/* The vendored trampoline measurer (from stackable_linux_bodypatch.c). We use
 * it to find the instruction-aligned relocatable length of the POST-syscall
 * tail: the syscall opcode `0f 05` itself is not relocatable (the decoder
 * rejects it), so — unlike a generic function-prologue hook — a raw
 * `mov eax,nr; syscall` STUB cannot be relocated by copying. Instead the hook
 * RE-ISSUES the syscall (it knows the nr; the args are still live in the
 * SysV syscall registers) and then replays only the relocatable tail. */
extern int stackable_linux_measure_original_trampoline(
    void *target, unsigned long min_patch_len, unsigned long max_scan,
    struct stackable_linux_trampoline_result *out);

/* Prologue of a classified syscall stub: `b8 <imm32>` (mov eax,nr, 5 bytes) +
 * `0f 05` (syscall, 2 bytes). */
#define AH_H1_STUB_PROLOGUE 7

/*
 * Per-site hook stub, emitted at run time into an RX page. For a classified
 * `mov eax,nr; syscall; <tail…>` stub the layout is:
 *
 *   ; --- log (save/restore every reg the syscall ABI + tail relies on) ---
 *   push rax..r11 (all args + scratch)
 *   mov eax,1 ; mov edi,2 ; movabs rsi,<msg> ; mov edx,<len> ; syscall   ; write(2)
 *   pop r11..rax
 *   ; --- passthrough: re-issue the ORIGINAL syscall (args still in regs) ---
 *   mov eax,<nr> ; syscall
 *   ; --- replay the relocatable post-syscall tail (copied verbatim) ---
 *   <tail bytes copied from site+7 .. site+7+tail_len>
 *   ; --- jump back into the target past the patched window ---
 *   movabs rax,<site + patch_len> ; jmp rax
 *
 * The message bytes live near the end of the same page. Returns the hook entry
 * or NULL.
 */
static unsigned char *ah_h1_emit_stub_hook(unsigned long site,
                                           long nr,
                                           const unsigned char *tail,
                                           unsigned long tail_len,
                                           unsigned long patch_len) {
  long mapped = stackable_linux_raw_syscall6(
      SYS_mmap, 0, 4096, PROT_READ | PROT_WRITE,
      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (mapped < 0) return (unsigned char *)0;
  unsigned char *page = (unsigned char *)(uintptr_t)mapped;

  char *msg = (char *)(page + 4096 - 64);
  long msglen = ah_h1_fmt_nr(msg, nr);

  unsigned char *p = page;

  /* push rax,rdi,rsi,rdx,r10,r8,r9,rcx,r11 */
  *p++ = 0x50;                          /* push rax */
  *p++ = 0x57;                          /* push rdi */
  *p++ = 0x56;                          /* push rsi */
  *p++ = 0x52;                          /* push rdx */
  *p++ = 0x41; *p++ = 0x52;             /* push r10 */
  *p++ = 0x41; *p++ = 0x50;             /* push r8  */
  *p++ = 0x41; *p++ = 0x51;             /* push r9  */
  *p++ = 0x51;                          /* push rcx */
  *p++ = 0x41; *p++ = 0x53;             /* push r11 */

  /* write(2, msg, msglen) */
  *p++ = 0xb8; *p++ = 0x01; *p++ = 0x00; *p++ = 0x00; *p++ = 0x00; /* mov eax,1 */
  *p++ = 0xbf; *p++ = 0x02; *p++ = 0x00; *p++ = 0x00; *p++ = 0x00; /* mov edi,2 */
  *p++ = 0x48; *p++ = 0xbe;                                        /* movabs rsi */
  { uint64_t m = (uint64_t)(uintptr_t)msg; memcpy(p, &m, 8); p += 8; }
  *p++ = 0xba;                                                     /* mov edx,len */
  { uint32_t l = (uint32_t)msglen; memcpy(p, &l, 4); p += 4; }
  *p++ = 0x0f; *p++ = 0x05;                                        /* syscall */

  /* pop r11,rcx,r9,r8,r10,rdx,rsi,rdi,rax */
  *p++ = 0x41; *p++ = 0x5b;             /* pop r11 */
  *p++ = 0x59;                          /* pop rcx */
  *p++ = 0x41; *p++ = 0x59;             /* pop r9  */
  *p++ = 0x41; *p++ = 0x58;             /* pop r8  */
  *p++ = 0x41; *p++ = 0x5a;             /* pop r10 */
  *p++ = 0x5a;                          /* pop rdx */
  *p++ = 0x5e;                          /* pop rsi */
  *p++ = 0x5f;                          /* pop rdi */
  *p++ = 0x58;                          /* pop rax */

  /* --- passthrough: re-issue original syscall (args live in rdi..r9) --- */
  *p++ = 0xb8;                          /* mov eax, <nr> */
  { uint32_t n = (uint32_t)nr; memcpy(p, &n, 4); p += 4; }
  *p++ = 0x0f; *p++ = 0x05;             /* syscall */

  /* --- replay the relocatable post-syscall tail verbatim --- */
  for (unsigned long i = 0; i < tail_len; i++) *p++ = tail[i];

  /* --- jump back into the target past the patched window --- */
  *p++ = 0x48; *p++ = 0xb8;             /* movabs rax, site + patch_len */
  { uint64_t back = (uint64_t)(site + patch_len); memcpy(p, &back, 8); p += 8; }
  *p++ = 0xff; *p++ = 0xe0;             /* jmp rax */

  (void)stackable_linux_raw_syscall6(SYS_mprotect, (long)(uintptr_t)page,
                                     4096, PROT_READ | PROT_EXEC, 0, 0, 0);
  return page;
}

/* Entry point the driver runs in the tracee. `req_addr` points at an
 * `struct ah_h1_request` in tracee memory. Returns the number of patched
 * sites. */
long ah_h1_install(unsigned long req_addr) {
  struct ah_h1_request *req = (struct ah_h1_request *)(uintptr_t)req_addr;
  if (req == NULL) return -1;
  req->patched_count = 0;
  req->last_diagnostic = 0;

  unsigned int n = req->site_count;
  if (n > AH_H1_MAX_SITES) n = AH_H1_MAX_SITES;

  for (unsigned int idx = 0; idx < n; ++idx) {
    unsigned long site = req->sites[idx].site_addr;
    long nr = req->sites[idx].nr;
    if (site == 0) continue;

    /* The classified prologue is `mov eax,nr; syscall` (7 bytes). The 14-byte
     * absolute-jump patch overruns into the post-syscall tail, so measure the
     * instruction-aligned tail length that makes patch_len >= 14. We need
     * tail_len >= 14 - 7 = 7 (instruction-aligned); the vendored decoder
     * verifies each tail instruction is relocatable (rejects RIP-relative /
     * control-flow), and returns the aligned copied_len. */
    unsigned long tail_start = site + AH_H1_STUB_PROLOGUE;
    struct stackable_linux_trampoline_result meas;
    int rc = stackable_linux_measure_original_trampoline(
        (void *)(uintptr_t)tail_start, 14 - AH_H1_STUB_PROLOGUE, 64, &meas);
    if (rc != 0 || meas.copied_len == 0) {
      req->last_diagnostic = meas.diagnostic ? meas.diagnostic : rc;
      continue;
    }
    unsigned long tail_len = meas.copied_len;
    unsigned long patch_len = AH_H1_STUB_PROLOGUE + tail_len;

    /* Build the hook: log + re-issue syscall + replay tail + jump back. */
    unsigned char *hook = ah_h1_emit_stub_hook(
        site, nr, (const unsigned char *)(uintptr_t)tail_start, tail_len,
        patch_len);
    if (hook == (unsigned char *)0) {
      req->last_diagnostic = 12; /* alloc-failed */
      continue;
    }

    /* Body-patch the site with a 14-byte absolute jump to the hook. */
    struct stackable_linux_patch_result patch;
    rc = stackable_linux_patch_absolute_jump_tx(
        (void *)(uintptr_t)site, (void *)hook, 1, &patch);
    if (rc != 0 || patch.patch_live != 1) {
      req->last_diagnostic = patch.diagnostic ? patch.diagnostic : rc;
      continue;
    }
    req->patched_count++;
  }

  return (long)req->patched_count;
}
