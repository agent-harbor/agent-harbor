/* h3_backstop.c — SBI-H3 seccomp PC-range backstop (in-tracee, libc-free).
 *
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Hybrid-mode primary interception is body-patching (`h1_installer.c`):
 * every reachable `0f 05` site the scan finds is rewritten to jump into a
 * per-nr hook. But a stripped / inlined / LTO'd binary can hide a syscall site
 * the scan MISSES — that raw syscall would then run un-intercepted. SBI-H3 is
 * the KERNEL-BOUNDARY BACKSTOP that catches exactly those misses.
 *
 * Mechanism (mirrors codetracer MCR's proven SIGSYS + PC-range filter, written
 * fresh here in libc-free C so the injected shim stays zero-DT_NEEDED):
 *
 *   A seccomp-BPF filter with a PC-RANGE ALLOWLIST. The shim's own `.text`
 *   (which contains the H1/H2 hooks, the trampolines, and the untraced re-issue
 *   stub below) is RET_ALLOW — so a body-patched site, whose `syscall` now
 *   executes from inside the shim's hook, never traps. Any OTHER syscall (a
 *   site the scan missed, whose `syscall` instruction is still in the TARGET's
 *   `.text`) is routed by syscall NR. There are two modes:
 *
 *   PRODUCTION hybrid mode (want_notif != 0):
 *     - execve(59) / execveat(322)              -> SECCOMP_RET_USER_NOTIF;
 *     - the H5 non-exec set: openat(257) write(1) close(3) connect(42)
 *                                               -> SECCOMP_RET_USER_NOTIF;
 *     - everything else                         -> SECCOMP_RET_ALLOW.
 *     A rewritten execve resets an in-process SIGSYS handler (the SBI-M4a
 *     failure), and an in-process SIGSYS handler CRASHES a multithreaded runtime
 *     like grok (the SBI-H4c finding), so BOTH the missed exec AND the missed
 *     H5 non-exec syscall are routed to an EXTERNAL notifier holding the listener
 *     fd — a separate process, multithread-safe, that applies the F3 exec-rewrite
 *     / F2 non-exec policy at the kernel boundary. No in-process SIGSYS handler
 *     is installed in production mode.
 *
 *   PURE IN-PROCESS proof mode (want_notif == 0):
 *     - execve + the H5 set + everything else   -> SECCOMP_RET_TRAP,
 *       delivered as SIGSYS to the offending thread; our in-process handler
 *       captures the syscall regs from the ucontext, LOGs `backstop caught
 *       nr=<n>`, RE-ISSUES the original via an allowlisted untraced stub, and
 *       writes the result back into the ucontext RAX. Used ONLY by the small
 *       single-threaded fixture SIGSYS proof.
 *
 * The shim `.text` [start,end) is computed at arm time from /proc/self/maps
 * (raw openat+read+close — no libc, no dl_iterate_phdr), anchored on the
 * address of a function defined IN this shim: the maps line whose executable
 * r-x range contains that anchor is the shim's code segment. All hooks,
 * trampolines and the untraced stub live in the same `.so`, so one contiguous
 * allowlist range covers them; the per-site hook pages emitted by
 * `ah_h1_emit_stub_hook` are separate mmap'd RX pages OUTSIDE that range — but
 * their `syscall` re-issues execute through the same allowlisted flow only when
 * the site was patched, and a patched site's syscall runs from the emitted hook
 * page. To keep those emitted-page re-issues from trapping, the arming call
 * also allowlists the untraced stub PC AND the emitted hook pages are covered
 * by a second range the caller supplies (see `ah_h3_arm` args).
 *
 * Everything uses raw syscalls only (via the vendored raw_syscall6), so it is
 * safe in a libc-less static-pie tracee and keeps the shim zero-DT_NEEDED.
 */

#include <stdint.h>
#include <stddef.h>

/* From stackable_linux_bodypatch.c (vendored). */
extern long stackable_linux_raw_syscall6(long nr, long a1, long a2, long a3,
                                         long a4, long a5, long a6);

/* ==========================================================================
 * x86_64 syscall numbers + seccomp / signal constants (self-contained so this
 * file does not depend on the host <linux/*> headers, which are not present in
 * a -ffreestanding -nostdlib build with libc dev headers unavailable).
 * ========================================================================== */
#define H3_NR_read        0
#define H3_NR_write       1
#define H3_NR_close       3
#define H3_NR_connect     42
#define H3_NR_rt_sigaction 13
#define H3_NR_mmap        9
#define H3_NR_openat      257
#define H3_NR_prctl       157
#define H3_NR_seccomp     317
#define H3_NR_execve      59
#define H3_NR_execveat    322
#define H3_NR_exit_group  231

#define H3_PROT_READ  0x1
#define H3_PROT_WRITE 0x2
#define H3_MAP_PRIVATE   0x02
#define H3_MAP_ANONYMOUS 0x20
#define H3_AT_FDCWD  (-100)
#define H3_O_RDONLY  0

/* prctl / seccomp */
#define H3_PR_SET_NO_NEW_PRIVS 38
#define H3_SECCOMP_SET_MODE_FILTER 1
#define H3_SECCOMP_FILTER_FLAG_NEW_LISTENER (1u << 3)

/* seccomp BPF return actions */
#define H3_SECCOMP_RET_KILL_PROCESS 0x80000000u
#define H3_SECCOMP_RET_TRAP         0x00030000u
#define H3_SECCOMP_RET_USER_NOTIF   0x7fc00000u
#define H3_SECCOMP_RET_ALLOW        0x7fff0000u

/* audit arch */
#define H3_AUDIT_ARCH_X86_64 0xc000003eu

/* rt_sigaction */
#define H3_SIGSYS      31
#define H3_SA_SIGINFO  0x00000004u
#define H3_SA_NODEFER  0x40000000u
#define H3_SA_RESTORER 0x04000000u

/* classic-BPF instruction classes / modes (from <linux/bpf_common.h>) */
#define BPF_LD   0x00
#define BPF_W    0x00
#define BPF_ABS  0x20
#define BPF_JMP  0x05
#define BPF_JEQ  0x10
#define BPF_JGE  0x30
#define BPF_K    0x00
#define BPF_RET  0x06

/* offsets into struct seccomp_data (arch at 4, instruction_pointer at 8). */
#define H3_SD_OFF_NR   0
#define H3_SD_OFF_ARCH 4
#define H3_SD_OFF_IP   8

struct h3_sock_filter {
  uint16_t code;
  uint8_t  jt;
  uint8_t  jf;
  uint32_t k;
};
struct h3_sock_fprog {
  uint16_t len;
  struct h3_sock_filter *filter;
};

#define BPF_STMT(code_, k_) { (uint16_t)(code_), 0, 0, (uint32_t)(k_) }
#define BPF_JUMP(code_, k_, jt_, jf_) \
  { (uint16_t)(code_), (uint8_t)(jt_), (uint8_t)(jf_), (uint32_t)(k_) }

/* ==========================================================================
 * Untraced-syscall stub. A single naked function whose ONLY `syscall`
 * instruction sits at a precisely-known PC. The BPF filter allowlists that PC
 * (a 1-instruction range). Every syscall the SIGSYS handler issues MUST go
 * through this stub, or it would re-trap and recurse. (Mirrors MCR's
 * `_ct_sigsys_untraced_syscall6`.)
 *
 * SysV in:   rdi=nr rsi=a1 rdx=a2 rcx=a3 r8=a4 r9=a5  (a6 unused here)
 * Linux out: rax=nr rdi=a1 rsi=a2 rdx=a3 r10=a4 r8=a5
 * ========================================================================== */
extern long ah_h3_untraced_syscall(long nr, long a1, long a2, long a3,
                                    long a4, long a5);
extern void ah_h3_untraced_pc_start(void);
extern void ah_h3_untraced_pc_end(void);

__asm__(
  ".text\n"
  ".globl ah_h3_untraced_syscall\n"
  ".type  ah_h3_untraced_syscall, @function\n"
  "ah_h3_untraced_syscall:\n"
  "    movq %rdi, %rax\n"   /* nr */
  "    movq %rsi, %rdi\n"   /* a1 */
  "    movq %rdx, %rsi\n"   /* a2 */
  "    movq %rcx, %rdx\n"   /* a3 */
  "    movq %r8,  %r10\n"   /* a4 */
  "    movq %r9,  %r8\n"    /* a5 */
  ".globl ah_h3_untraced_pc_start\n"
  "ah_h3_untraced_pc_start:\n"
  "    syscall\n"
  ".globl ah_h3_untraced_pc_end\n"
  "ah_h3_untraced_pc_end:\n"
  "    retq\n"
  ".size ah_h3_untraced_syscall, .-ah_h3_untraced_syscall\n"
);

/* rt_sigreturn trampoline: rt_sigaction needs a restorer with SA_RESTORER when
 * we bypass libc. It just issues `rt_sigreturn` (nr 15). */
extern void ah_h3_sigreturn(void);
__asm__(
  ".text\n"
  ".globl ah_h3_sigreturn\n"
  ".type  ah_h3_sigreturn, @function\n"
  "ah_h3_sigreturn:\n"
  "    movq $15, %rax\n"   /* __NR_rt_sigreturn */
  "    syscall\n"
  ".size ah_h3_sigreturn, .-ah_h3_sigreturn\n"
);

/* Raw syscall helpers routed through the UNTRACED stub — used inside the SIGSYS
 * handler so they don't re-trap. */
static long h3_u_write(long fd, const void *buf, long n) {
  return ah_h3_untraced_syscall(H3_NR_write, fd, (long)(uintptr_t)buf, n, 0, 0);
}

/* Raw syscall helpers routed through the shim's own .text (allowlisted range)
 * — used only at ARM time, before the SIGSYS path is live, or from within the
 * shim body which is itself allowlisted. */
static long h3_sc(long nr, long a1, long a2, long a3, long a4, long a5) {
  return stackable_linux_raw_syscall6(nr, a1, a2, a3, a4, a5, 0);
}

/* ==========================================================================
 * Shim .text range discovery via /proc/self/maps (libc-free).
 *
 * Anchor on the address of a function defined in this shim, then find the r-x
 * maps line whose [start,end) contains the anchor. Parses hex ranges + perms
 * with a tiny hand-rolled scanner (no sscanf).
 * ========================================================================== */

static unsigned long h3_anchor(void) {
  return (unsigned long)(uintptr_t)&h3_anchor;
}

/* Parse a lowercase/uppercase hex run starting at *pp; advance *pp past it. */
static unsigned long h3_parse_hex(const char **pp, const char *end) {
  unsigned long v = 0;
  const char *p = *pp;
  while (p < end) {
    char c = *p;
    unsigned d;
    if (c >= '0' && c <= '9') d = (unsigned)(c - '0');
    else if (c >= 'a' && c <= 'f') d = (unsigned)(c - 'a' + 10);
    else if (c >= 'A' && c <= 'F') d = (unsigned)(c - 'A' + 10);
    else break;
    v = (v << 4) | d;
    p++;
  }
  *pp = p;
  return v;
}

/* Find the executable maps range covering `anchor`. Returns 1 on success and
 * writes [*start,*end); 0 on failure. */
static int h3_find_text_range(unsigned long anchor, unsigned long *start,
                              unsigned long *end) {
  long fd = h3_sc(H3_NR_openat, H3_AT_FDCWD,
                  (long)(uintptr_t) "/proc/self/maps", H3_O_RDONLY, 0, 0);
  if (fd < 0) return 0;

  /* Read the whole file into a scratch mmap in chunks. maps can be large; a
   * 256 KiB buffer is ample for a freshly-injected shim's tiny map. */
  unsigned long cap = 256 * 1024;
  long m = h3_sc(H3_NR_mmap, 0, (long)cap, H3_PROT_READ | H3_PROT_WRITE,
                 H3_MAP_PRIVATE | H3_MAP_ANONYMOUS, -1);
  if (m < 0) { h3_sc(H3_NR_close, fd, 0, 0, 0, 0); return 0; }
  char *buf = (char *)(uintptr_t)m;
  unsigned long total = 0;
  for (;;) {
    if (total >= cap) break;
    long r = h3_sc(H3_NR_read, fd, (long)(uintptr_t)(buf + total),
                   (long)(cap - total), 0, 0);
    if (r <= 0) break;
    total += (unsigned long)r;
  }
  h3_sc(H3_NR_close, fd, 0, 0, 0, 0);

  int found = 0;
  const char *p = buf;
  const char *eob = buf + total;
  while (p < eob) {
    /* line: "<start>-<end> <perms> ..." */
    const char *lp = p;
    /* find end-of-line */
    const char *le = lp;
    while (le < eob && *le != '\n') le++;

    const char *cur = lp;
    unsigned long s = h3_parse_hex(&cur, le);
    if (cur < le && *cur == '-') {
      cur++;
      unsigned long e = h3_parse_hex(&cur, le);
      /* skip the single space, then perms (4 chars: rwxp) */
      if (cur < le && *cur == ' ') cur++;
      /* perms field */
      char perm_x = (cur + 2 < le) ? cur[2] : '-';
      if (perm_x == 'x' && anchor >= s && anchor < e) {
        *start = s;
        *end = e;
        found = 1;
        break;
      }
    }
    p = (le < eob) ? le + 1 : eob;
  }
  return found;
}

/* ==========================================================================
 * In-process SIGSYS handler (SA_SIGINFO). Reads the syscall nr + args from the
 * ucontext gregs, LOGs, re-issues via the untraced stub, writes the return
 * value back to the ucontext RAX, returns. Re-entrancy guarded.
 *
 * We access ucontext gregs by fixed byte offsets (x86_64 mcontext layout) to
 * avoid pulling in <ucontext.h> under -ffreestanding. On x86_64 glibc/musl,
 * ucontext_t has: uc_flags(8) uc_link(8) uc_stack(24) then uc_mcontext, whose
 * first field is `gregs[23]` (each 8 bytes). So gregs[0] is at offset
 * 8+8+24 = 40 within ucontext_t. The gregs indices (from <sys/ucontext.h>):
 *   R8=0 R9=1 R10=2 R11=3 R12=4 R13=5 R14=6 R15=7 RDI=8 RSI=9 RBP=10 RBX=11
 *   RDX=12 RAX=13 RCX=14 RSP=15 RIP=16 EFL=17 ...
 * ========================================================================== */
#define H3_UC_MCONTEXT_GREGS_OFF 40
#define H3_GREG_R8   0
#define H3_GREG_R9   1
#define H3_GREG_R10  2
#define H3_GREG_RDI  8
#define H3_GREG_RSI  9
#define H3_GREG_RDX  12
#define H3_GREG_RAX  13

static long *h3_gregs(void *uctx) {
  return (long *)((unsigned char *)uctx + H3_UC_MCONTEXT_GREGS_OFF);
}

/* Re-entrancy guard (single-threaded fixtures; a plain int is sufficient — the
 * fixtures issuing missed syscalls are single-threaded, matching H3's proof
 * scope). */
static volatile int h3_in_handler = 0;

/* Stats — observable from the driver via exported getters (tests). */
static volatile unsigned long h3_stat_trapped = 0;

unsigned long ah_h3_stat_trapped(void);
unsigned long ah_h3_stat_trapped(void) { return h3_stat_trapped; }

/* Format "backstop caught nr=<n>\n" into buf (cap >= 32); return length. */
static long h3_fmt(char *buf, long nr) {
  const char pfx[] = "backstop caught nr=";
  long k = 0;
  for (const char *s = pfx; *s; ++s) buf[k++] = *s;
  if (nr == 0) {
    buf[k++] = '0';
  } else if (nr < 0) {
    buf[k++] = '-';
    /* not expected, but be safe */
    unsigned long v = (unsigned long)(-nr);
    char tmp[20]; long t = 0;
    while (v) { tmp[t++] = (char)('0' + (v % 10)); v /= 10; }
    while (t) buf[k++] = tmp[--t];
  } else {
    unsigned long v = (unsigned long)nr;
    char tmp[20]; long t = 0;
    while (v) { tmp[t++] = (char)('0' + (v % 10)); v /= 10; }
    while (t) buf[k++] = tmp[--t];
  }
  buf[k++] = '\n';
  return k;
}

/* The SIGSYS handler. `info` (siginfo_t*) — si_syscall is at a fixed offset;
 * we instead read the nr from ucontext RAX (the Linux syscall nr register),
 * which is what the trap captured. */
static void h3_sigsys_handler(int sig, void *info, void *uctx) {
  (void)sig; (void)info;
  long *g = h3_gregs(uctx);

  if (h3_in_handler) {
    /* Should be unreachable — every syscall the handler issues goes through
     * the allowlisted untraced stub. Hard-fail loudly if the invariant breaks
     * (mirrors MCR). */
    const char msg[] = "[ah-h3] FATAL: SIGSYS re-entered (allowlist bug)\n";
    (void)h3_u_write(2, msg, (long)sizeof(msg) - 1);
    (void)ah_h3_untraced_syscall(H3_NR_exit_group, 78, 0, 0, 0, 0);
    return;
  }
  h3_in_handler = 1;

  long nr   = g[H3_GREG_RAX];
  long a1   = g[H3_GREG_RDI];
  long a2   = g[H3_GREG_RSI];
  long a3   = g[H3_GREG_RDX];
  long a4   = g[H3_GREG_R10];
  long a5   = g[H3_GREG_R8];

  /* LOG. */
  char line[48];
  long len = h3_fmt(line, nr);
  (void)h3_u_write(2, line, len);

  /* Re-issue the original syscall via the allowlisted untraced stub. */
  long rv = ah_h3_untraced_syscall(nr, a1, a2, a3, a4, a5);

  /* Write the result back so the trapped `syscall` instruction "returns" rv. */
  g[H3_GREG_RAX] = rv;

  h3_stat_trapped++;
  h3_in_handler = 0;
}

/* ==========================================================================
 * BPF filter builder + install.
 *
 * The allowlist covers TWO ranges:
 *   1. the shim's own .text [text_start, text_end)  (hooks/trampolines/handler
 *      + the untraced stub, since the stub is in .text too);
 *   2. an optional emitted-hook-pages range [hook_start, hook_end) covering the
 *      RX pages `ah_h1_emit_stub_hook` mmap'd (a patched site's `syscall`
 *      re-issue executes from there). When hook_end == 0 this range is omitted.
 *
 * Everything else is routed by nr. There are two production shapes:
 *
 *   want_notif == 0 (pure in-process proof mode):
 *     execve/execveat        -> TRAP (in-process SIGSYS handler)
 *     every other non-alw nr -> TRAP (the fixture backstop proof keys on this)
 *
 *   want_notif != 0 (production hybrid mode):
 *     execve/execveat        -> USER_NOTIF (external notifier does the F3 rewrite)
 *     H5 non-exec set        -> USER_NOTIF (external notifier does the F2 policy):
 *                                 openat(257) write(1) close(3) connect(42)
 *     every other non-alw nr -> ALLOW (run un-interposed; keeping steady-state
 *                                 overhead near-zero — only H5-relevant + exec
 *                                 misses wake the notifier, and the in-`.text`
 *                                 body-patch is the primary route for all of
 *                                 them so misses are RARE by construction)
 *
 * Routing the H5 non-exec set to USER_NOTIF (not RET_TRAP) is the SBI-H4c fix:
 * the external notifier is multithread-safe (a separate process, no in-process
 * SIGSYS handler), so a heavily multithreaded runtime like grok no longer
 * crashes — while a MISSED openat/write/close/connect is no longer silently
 * RET_ALLOW'd, it is caught + policy-applied at the kernel boundary.
 *
 * We fold the shape into a flat classic-BPF program computed at run time so the
 * jump offsets stay correct regardless of which optional ranges are present.
 * For simplicity + robustness we compare only the low 32 bits of the IP after
 * asserting both ranges share the same high 32 bits (true for a single
 * contiguous user mapping on x86_64).
 * ========================================================================== */

static int h3_last_errno = 0;
static int h3_last_stage = 0;
int ah_h3_last_errno(void);
int ah_h3_last_stage(void);
int ah_h3_last_errno(void) { return h3_last_errno; }
int ah_h3_last_stage(void) { return h3_last_stage; }

/* Install the sigaction(SIGSYS) handler via raw rt_sigaction. */
static int h3_install_sigaction(void) {
  /* struct kernel_sigaction { void *handler; unsigned long flags; void
   * *restorer; sigset_t mask; }  — x86_64 layout, sigsetsize = 8. */
  struct {
    void *handler;
    unsigned long flags;
    void *restorer;
    unsigned long mask;
  } ksa;
  ksa.handler = (void *)&h3_sigsys_handler;
  ksa.flags = H3_SA_SIGINFO | H3_SA_NODEFER | H3_SA_RESTORER;
  ksa.restorer = (void *)&ah_h3_sigreturn;
  ksa.mask = 0;
  long rc = h3_sc(H3_NR_rt_sigaction, H3_SIGSYS, (long)(uintptr_t)&ksa, 0,
                  8 /* sigsetsize */, 0);
  if (rc < 0) { h3_last_errno = (int)(-rc); h3_last_stage = 3; return -1; }
  return 0;
}

/*
 * Build the filter into `prog` (caller-provided array, capacity >= 24), return
 * the instruction count. Layout (indices are absolute; jt/jf are relative to
 * the NEXT instruction):
 *
 *   00 ld  arch
 *   01 jne X86_64 -> KILL                                  [jf -> KILL]
 *   02 ld  IP[hi]
 *   03 jne hi_common -> nr-dispatch                        [jf -> NRDISP]
 *   04 ld  IP[lo]
 *   05 jge lo_text_start -> 06 else -> after-text
 *   06 jlt lo_text_end   -> ALLOW  (encoded as jge lo_text_end -> after-text)
 *      ... i.e.:
 *   05 jge lo_text_start ? continue : NRDISP
 *   06 jge lo_text_end   ? (hook-range or NRDISP) : ALLOW
 *
 * To keep it simple and always-correct we generate the program in a fixed
 * template and patch the k-values + jump targets by absolute index.
 */

/* Absolute-indexed program with two IP ranges. We compute indices explicitly.
 *
 *  0: LD arch
 *  1: JEQ arch==X86_64 ? 2 : KILL
 *  2: LD IP hi
 *  3: JEQ hi==hi_common ? 4(text-lo) : NRDISP
 *  4: LD IP lo
 *  5: JGE lo>=text_start ? 6 : HOOKCHK        (below text -> maybe hook range)
 *  6: JGE lo>=text_end   ? HOOKCHK : ALLOW    (in text -> allow)
 *  7: (HOOKCHK) LD IP lo    [redundant load kept for clarity/robustness]
 *  8: JGE lo>=hook_start ? 9 : NRDISP
 *  9: JGE lo>=hook_end   ? NRDISP : ALLOW
 * 10: (NRDISP) LD nr
 * 11: JEQ nr==execve   ? EXECACT : 12
 * 12: JEQ nr==execveat ? EXECACT : 13
 * 13: JEQ nr==openat   ? NONEXEC_H5 : 14
 * 14: JEQ nr==write    ? NONEXEC_H5 : 15
 * 15: JEQ nr==close    ? NONEXEC_H5 : 16
 * 16: JEQ nr==connect  ? NONEXEC_H5 : NONEXEC_OTHER
 * 17: (EXECACT)       RET exec_action        (USER_NOTIF | TRAP)
 * 18: (NONEXEC_H5)    RET h5_action          (USER_NOTIF | TRAP)
 * 19: (NONEXEC_OTHER) RET other_action       (ALLOW    | TRAP)
 * 20: (TRAP)          RET TRAP               (targeted by KILL-fallthrough only)
 * 21: (ALLOW)         RET ALLOW
 * 22: (KILL)          RET KILL
 *
 * The three RET_* action slots are computed per mode:
 *   want_notif != 0 : exec_action=USER_NOTIF, h5_action=USER_NOTIF,
 *                     other_action=ALLOW.
 *   want_notif == 0 : exec_action=TRAP, h5_action=TRAP, other_action=TRAP
 *                     (the pure in-process proof traps EVERY non-alw syscall).
 *
 * When hook_end==0 the HOOKCHK block still exists but is a no-op: with
 * hook_start==hook_end==0, insn 8 (lo>=0) is always taken -> 9; insn 9 (lo>=0)
 * always taken -> NRDISP.
 */
static int h3_build_filter(struct h3_sock_filter *prog,
                           unsigned long text_start, unsigned long text_end,
                           unsigned long hook_start, unsigned long hook_end,
                           int want_notif, unsigned int *hi_common_out) {
  uint32_t lo_text_start = (uint32_t)text_start;
  uint32_t lo_text_end   = (uint32_t)text_end;
  uint32_t hi_common     = (uint32_t)(text_start >> 32);
  uint32_t lo_hook_start = (uint32_t)hook_start;
  uint32_t lo_hook_end   = (uint32_t)hook_end;

  if (hi_common_out) *hi_common_out = hi_common;

  /* SBI-H4c backstop fix — see the block comment above `h3_build_filter`.
   *
   * Production (want_notif) mode routes BOTH the exec pair AND the H5 non-exec
   * set (openat/write/close/connect) to USER_NOTIF, so the EXTERNAL notifier
   * (multithread-safe: separate process, no in-process SIGSYS) applies the F3
   * exec-rewrite / F2 non-exec policy at the kernel boundary. Every OTHER
   * non-allowlisted syscall RET_ALLOWs (runs natively) — keeping steady-state
   * overhead near-zero, since the primary route for exec + H5 is always the
   * in-`.text` body-patch, so a USER_NOTIF wake means a genuine scan MISS.
   *
   * Routing the H5 non-exec set through RET_TRAP → an in-process SIGSYS handler
   * is precisely what CRASHED real grok (a ~30-thread runtime with its own
   * SA_ONSTACK GC/stack handlers; verified: arm-only exits 139). Moving it off
   * in-process SIGSYS onto USER_NOTIF is the fix.
   *
   * The pure-in-process (want_notif==0) proof mode KEEPS RET_TRAP for exec + H5
   * + everything else so the small single-threaded fixture backstop test still
   * exercises the SIGSYS handler. */
  uint32_t exec_action  = want_notif ? H3_SECCOMP_RET_USER_NOTIF
                                     : H3_SECCOMP_RET_TRAP;
  uint32_t h5_action    = want_notif ? H3_SECCOMP_RET_USER_NOTIF
                                     : H3_SECCOMP_RET_TRAP;
  uint32_t other_action = want_notif ? H3_SECCOMP_RET_ALLOW
                                     : H3_SECCOMP_RET_TRAP;

  /* Absolute indices (must match the comment above). */
  const int I_NRDISP        = 10;
  const int I_EXECACT       = 17;
  const int I_NONEXEC_H5    = 18;
  const int I_NONEXEC_OTHER = 19;
  const int I_ALLOW         = 21;
  const int I_KILL          = 22;
  const int I_HOOKCHK       = 7;

  int i = 0;
  /* 0 */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS, H3_SD_OFF_ARCH); i++;
  /* 1 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_AUDIT_ARCH_X86_64, 0, (uint8_t)(I_KILL - (i + 1))); i++;
  /* 2 */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS, H3_SD_OFF_IP + 4); i++;
  /* 3 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        hi_common, 0, (uint8_t)(I_NRDISP - (i + 1))); i++;
  /* 4 */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS, H3_SD_OFF_IP); i++;
  /* 5 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K,
                        lo_text_start, 0, (uint8_t)(I_HOOKCHK - (i + 1))); i++;
  /* 6 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K,
                        lo_text_end, (uint8_t)(I_HOOKCHK - (i + 1)),
                        (uint8_t)(I_ALLOW - (i + 1))); i++;
  /* 7 HOOKCHK */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS, H3_SD_OFF_IP); i++;
  /* 8 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K,
                        lo_hook_start, 0, (uint8_t)(I_NRDISP - (i + 1))); i++;
  /* 9 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K,
                        lo_hook_end, (uint8_t)(I_NRDISP - (i + 1)),
                        (uint8_t)(I_ALLOW - (i + 1))); i++;
  /* 10 NRDISP */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS, H3_SD_OFF_NR); i++;
  /* 11 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_execve, (uint8_t)(I_EXECACT - (i + 1)), 0); i++;
  /* 12 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_execveat, (uint8_t)(I_EXECACT - (i + 1)), 0); i++;
  /* 13 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_openat, (uint8_t)(I_NONEXEC_H5 - (i + 1)), 0); i++;
  /* 14 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_write, (uint8_t)(I_NONEXEC_H5 - (i + 1)), 0); i++;
  /* 15 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_close, (uint8_t)(I_NONEXEC_H5 - (i + 1)), 0); i++;
  /* 16 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_connect, (uint8_t)(I_NONEXEC_H5 - (i + 1)),
                        (uint8_t)(I_NONEXEC_OTHER - (i + 1))); i++;
  /* 17 EXECACT */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, exec_action); i++;
  /* 18 NONEXEC_H5 */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, h5_action); i++;
  /* 19 NONEXEC_OTHER */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, other_action); i++;
  /* 20 TRAP */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, H3_SECCOMP_RET_TRAP); i++;
  /* 21 ALLOW */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, H3_SECCOMP_RET_ALLOW); i++;
  /* 22 KILL */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, H3_SECCOMP_RET_KILL_PROCESS); i++;

  return i;
}

/*
 * Arm the backstop.
 *
 *   want_notif == 0 : pure in-process mode — all non-allowlisted syscalls
 *                     (including exec) trap to the SIGSYS handler. Used by the
 *                     in-process non-exec proof.
 *   want_notif != 0 : execve/execveat -> USER_NOTIF; the seccomp() is invoked
 *                     with SECCOMP_FILTER_FLAG_NEW_LISTENER and the returned
 *                     listener fd is stored into *out_listener_fd.
 *
 * `hook_start`/`hook_end` optionally allowlist the emitted-hook RX page range
 * (a patched site re-issues its original syscall from that page). Pass 0/0 to
 * omit.
 *
 * Returns 0 on success, negative on failure (see ah_h3_last_stage/errno).
 */
long ah_h3_arm(int want_notif, unsigned long hook_start, unsigned long hook_end,
               long *out_listener_fd);
long ah_h3_arm(int want_notif, unsigned long hook_start, unsigned long hook_end,
               long *out_listener_fd) {
  if (out_listener_fd) *out_listener_fd = -1;

  unsigned long text_start = 0, text_end = 0;
  if (!h3_find_text_range(h3_anchor(), &text_start, &text_end)) {
    h3_last_stage = 1;
    return -1;
  }

  /* The untraced stub + handler live in .text, so they are already covered.
   * Sanity: both text bounds share the high 32 bits with the hook range (if
   * present); if not, drop the hook range rather than emit a wrong filter. */
  if (hook_end != 0) {
    if ((uint32_t)(text_start >> 32) != (uint32_t)(hook_start >> 32) ||
        (uint32_t)(text_start >> 32) != (uint32_t)((hook_end - 1) >> 32)) {
      hook_start = 0;
      hook_end = 0;
    }
  }

  /* Install the SIGSYS handler BEFORE the filter (once armed, every
   * out-of-range non-exec syscall traps — the handler must already exist).
   *
   * SBI-H4c: ONLY install it in pure-in-process (want_notif==0) mode. In
   * production USER_NOTIF mode non-exec misses now RET_ALLOW and exec routes to
   * the external notifier, so NOTHING routes to RET_TRAP — the in-process
   * SIGSYS handler would never fire, and installing it on a big runtime (grok
   * installs its own SA_ONSTACK SIGSEGV/SIGBUS handlers) is needless
   * interference. Skipping it is part of the fix that stops grok crashing. */
  if (!want_notif) {
    if (h3_install_sigaction() != 0) {
      return -1;
    }
  }

  struct h3_sock_filter prog[24];
  unsigned int hi_common = 0;
  int n = h3_build_filter(prog, text_start, text_end, hook_start, hook_end,
                          want_notif, &hi_common);

  struct h3_sock_fprog fp;
  fp.len = (uint16_t)n;
  fp.filter = prog;

  if (h3_sc(H3_NR_prctl, H3_PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0) {
    h3_last_stage = 4;
    return -1;
  }

  unsigned int flags = want_notif ? H3_SECCOMP_FILTER_FLAG_NEW_LISTENER : 0;
  long rc = h3_sc(H3_NR_seccomp, H3_SECCOMP_SET_MODE_FILTER, (long)flags,
                  (long)(uintptr_t)&fp, 0, 0);
  if (rc < 0) {
    h3_last_errno = (int)(-rc);
    h3_last_stage = 5;
    return -1;
  }
  if (want_notif) {
    /* rc is the listener fd. */
    if (out_listener_fd) *out_listener_fd = rc;
  }
  return 0;
}

/* ==========================================================================
 * Single-arg request entry for the ptrace driver.
 *
 * The SBI-M2 driver runs an in-tracee function via `call_fn_with_trap`, which
 * passes ONE argument (rdi) and reads the return value (rax). To arm the
 * backstop with the full parameter set (want_notif + the optional hook-pool
 * range + a place to write the listener fd), the driver writes an
 * `ah_h3_arm_request` into a tracee scratch page and calls `ah_h3_arm_req`
 * with its address. The function fills `want_notif`/`hook_start`/`hook_end`
 * (the caller may leave hook_start/end 0 to auto-discover the H1 hook pool via
 * `ah_h1_hook_pool_start/end` — declared weak so this file links standalone in
 * pure-in-process tests that omit h1_installer.c) and writes back
 * `rc`/`listener_fd`/`last_stage`/`last_errno`.
 * ========================================================================== */

/* Weak refs to the H1 hook-pool bounds. When h1_installer.c is linked in, these
 * resolve to the real pool; in a standalone backstop test they stay 0 and the
 * hook range is simply omitted. */
__attribute__((weak)) unsigned long ah_h1_hook_pool_start(void);
__attribute__((weak)) unsigned long ah_h1_hook_pool_end(void);

/* Defined below — export the USER_NOTIF listener fd over SCM_RIGHTS. */
long ah_h3_send_listener_fd(const char *sock_path, long fd);

struct ah_h3_arm_request {
  int           want_notif;    /* in: 0 pure-in-process, 1 exec->user_notif */
  int           auto_hook;     /* in: 1 = auto-discover H1 hook pool range */
  unsigned long hook_start;    /* in/out: explicit hook range (if !auto_hook) */
  unsigned long hook_end;
  unsigned long notify_sock;   /* in: char* AF_UNIX path to export the listener
                                *     fd via SCM_RIGHTS (0 = do not export) */
  long          rc;            /* out: 0 ok, <0 fail */
  long          listener_fd;   /* out: >=0 when want_notif */
  long          send_rc;       /* out: 0 if fd exported ok, else <0 / unset */
  int           last_stage;    /* out */
  int           last_errno;    /* out */
  unsigned long text_start;    /* out: discovered shim .text bounds */
  unsigned long text_end;
};

long ah_h3_arm_req(unsigned long req_addr);
long ah_h3_arm_req(unsigned long req_addr) {
  struct ah_h3_arm_request *req = (struct ah_h3_arm_request *)(uintptr_t)req_addr;
  if (!req) return -1;

  unsigned long hs = req->hook_start;
  unsigned long he = req->hook_end;
  if (req->auto_hook) {
    if (&ah_h1_hook_pool_start && &ah_h1_hook_pool_end) {
      hs = ah_h1_hook_pool_start();
      he = ah_h1_hook_pool_end();
    } else {
      hs = 0;
      he = 0;
    }
  }

  long listener = -1;
  long rc = ah_h3_arm(req->want_notif, hs, he, &listener);

  /* Export the listener fd to an external notifier, if requested. This MUST
   * happen while the filter is armed (the listener fd is valid) and BEFORE
   * detach. The send itself uses raw socket/connect/sendmsg from the shim's
   * .text (allowlisted), so it does not trap. */
  long send_rc = 0;
  if (rc == 0 && req->want_notif && listener >= 0 && req->notify_sock != 0) {
    send_rc = ah_h3_send_listener_fd((const char *)(uintptr_t)req->notify_sock,
                                     listener);
  }

  /* Report discovered shim .text bounds for diagnostics. */
  unsigned long ts = 0, te = 0;
  (void)h3_find_text_range(h3_anchor(), &ts, &te);

  req->rc = rc;
  req->listener_fd = listener;
  req->send_rc = send_rc;
  req->last_stage = h3_last_stage;
  req->last_errno = h3_last_errno;
  req->text_start = ts;
  req->text_end = te;
  return rc;
}

/* ==========================================================================
 * USER_NOTIF listener-fd export (SCM_RIGHTS).
 *
 * When armed with want_notif, `ah_h3_arm` captures a listener fd. That fd lives
 * in the TRACEE; an external supervising notifier must hold it to service
 * SECCOMP_IOCTL_NOTIF_RECV on missed execs. We send it out over an AF_UNIX
 * socket (path from a caller-provided string) via SCM_RIGHTS. Libc-free: raw
 * socket/connect/sendmsg only.
 * ========================================================================== */
#define H3_NR_socket   41
#define H3_NR_connect  42
#define H3_NR_sendmsg  46
#define H3_AF_UNIX     1
#define H3_SOCK_STREAM 1
#define H3_SOL_SOCKET  1
#define H3_SCM_RIGHTS  1

/* Build an AF_UNIX sockaddr for `path` into sa (>=110 bytes). Returns len. */
static unsigned long h3_sockaddr_un(unsigned char *sa, const char *path) {
  unsigned long plen = 0;
  while (path[plen]) plen++;
  if (plen >= 108) return 0;
  sa[0] = H3_AF_UNIX & 0xff;
  sa[1] = (H3_AF_UNIX >> 8) & 0xff;
  for (unsigned long i = 0; i < plen; i++) sa[2 + i] = (unsigned char)path[i];
  sa[2 + plen] = 0;
  return 2 + plen + 1;
}

/* Send `fd` to the notifier listening on `sock_path` via SCM_RIGHTS. One data
 * byte 'F' accompanies the ancillary fd (recvmsg needs >= 1 iovec byte).
 * Returns 0 on success, -1 on failure. */
long ah_h3_send_listener_fd(const char *sock_path, long fd);
long ah_h3_send_listener_fd(const char *sock_path, long fd) {
  if (!sock_path || !sock_path[0] || fd < 0) return -1;
  long s = h3_sc(H3_NR_socket, H3_AF_UNIX, H3_SOCK_STREAM, 0, 0, 0);
  if (s < 0) return -1;

  unsigned char sa[112];
  unsigned long sa_len = h3_sockaddr_un(sa, sock_path);
  if (sa_len == 0) { h3_sc(H3_NR_close, s, 0, 0, 0, 0); return -1; }
  if (h3_sc(H3_NR_connect, s, (long)(uintptr_t)sa, (long)sa_len, 0, 0) < 0) {
    h3_sc(H3_NR_close, s, 0, 0, 0, 0);
    return -1;
  }

  /* struct iovec { void *base; size_t len; } */
  char databuf[1]; databuf[0] = 'F';
  struct { void *base; unsigned long len; } iov;
  iov.base = databuf;
  iov.len = 1;

  /* cmsghdr: { size_t cmsg_len; int cmsg_level; int cmsg_type; } + int fd.
   * CMSG_ALIGN(sizeof(cmsghdr)) == 16 on x86_64; data (one int) follows. Total
   * control buffer = CMSG_SPACE(sizeof(int)) = 16 + 8 = 24 (aligned). */
  unsigned char cbuf[24];
  for (unsigned i = 0; i < sizeof(cbuf); i++) cbuf[i] = 0;
  /* cmsg_len = CMSG_LEN(sizeof(int)) = 16 (header) + 4 = 20 */
  unsigned long *cmsg_len = (unsigned long *)cbuf;
  int *cmsg_level = (int *)(cbuf + 8);
  int *cmsg_type = (int *)(cbuf + 12);
  int *cmsg_data = (int *)(cbuf + 16);
  *cmsg_len = 20;
  *cmsg_level = H3_SOL_SOCKET;
  *cmsg_type = H3_SCM_RIGHTS;
  *cmsg_data = (int)fd;

  /* struct msghdr { void *name; socklen_t namelen; struct iovec *iov;
   *                 size_t iovlen; void *control; size_t controllen;
   *                 int flags; }  — x86_64 layout. */
  struct {
    void *name; unsigned int namelen; unsigned int _pad;
    void *iov; unsigned long iovlen;
    void *control; unsigned long controllen;
    int flags; unsigned int _pad2;
  } msg;
  msg.name = 0; msg.namelen = 0; msg._pad = 0;
  msg.iov = &iov; msg.iovlen = 1;
  msg.control = cbuf; msg.controllen = 24;
  msg.flags = 0; msg._pad2 = 0;

  long rc = h3_sc(H3_NR_sendmsg, s, (long)(uintptr_t)&msg, 0, 0, 0);
  h3_sc(H3_NR_close, s, 0, 0, 0, 0);
  return rc >= 0 ? 0 : -1;
}

/* Exported PC markers so the driver / tests can read the allowlist bounds. */
unsigned long ah_h3_text_start(void);
unsigned long ah_h3_text_end(void);
unsigned long ah_h3_text_start(void) {
  unsigned long s = 0, e = 0;
  if (!h3_find_text_range(h3_anchor(), &s, &e)) return 0;
  return s;
}
unsigned long ah_h3_text_end(void) {
  unsigned long s = 0, e = 0;
  if (!h3_find_text_range(h3_anchor(), &s, &e)) return 0;
  return e;
}
