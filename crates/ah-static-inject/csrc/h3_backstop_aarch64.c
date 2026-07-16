/* h3_backstop_aarch64.c — SBI-A5b seccomp PC-range backstop (aarch64).
 *
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AArch64 sibling of h3_backstop.c, bounded to the SBI-A5b scope: the
 * seccomp-BPF filter with a PC-RANGE ALLOWLIST plus the in-process `SIGSYS`
 * backstop that catches a scan-MISSED (deliberately-unpatched) `svc` site and
 * re-issues it through an allowlisted untraced stub.
 *
 * The mechanism is byte-for-byte the same SHAPE as the proven x86_64 backstop;
 * only the arch-specific pieces differ:
 *   - seccomp arch constant: AUDIT_ARCH_X86_64 -> AUDIT_ARCH_AARCH64;
 *   - syscall numbers: x86_64 -> aarch64 (asm-generic) values;
 *   - the untraced re-issue stub: `syscall` -> `movz x8,#..; svc #0` ABI
 *     (nr in x8, args x0..x5, return in x0);
 *   - the SIGSYS handler reads the trapped registers from the aarch64 signal
 *     `ucontext_t.uc_mcontext` (`.regs[0..30]`, `.sp`, `.pc`) instead of the
 *     x86_64 `mcontext.gregs[]`.
 * The BPF program layout (check `.arch`, PC-range check on
 * `.instruction_pointer`, RET_ALLOW for allowlisted PCs, RET_TRAP / USER_NOTIF
 * routing by nr otherwise) is arch-agnostic and kept identical to the x86_64
 * filter so the PC-range logic is shared.
 *
 * The USER_NOTIF external-notifier exec path (src/notifier.rs) is OUT OF SCOPE
 * for A5b — only the seccomp filter + in-process SIGSYS backstop for the
 * non-exec proof is ported here, exactly what `hybrid_backstop_aarch64.rs`
 * proves. The `want_notif != 0` production shape (execve/H5 -> USER_NOTIF) is
 * kept so the arming API matches x86_64, but no aarch64 notifier consumes it
 * in this milestone.
 *
 * Everything uses raw syscalls only (via the vendored A64 raw_syscall6), so it
 * is safe in a libc-less static-pie tracee and keeps the shim zero-DT_NEEDED.
 */

#include <stdint.h>
#include <stddef.h>

/* From stackable_linux_bodypatch_aarch64.c (vendored). */
extern long stackable_linux_aarch64_raw_syscall6(long nr, long a1, long a2,
                                                 long a3, long a4, long a5,
                                                 long a6);

/* ==========================================================================
 * aarch64 (asm-generic) syscall numbers + seccomp / signal constants
 * (self-contained so this file does not depend on the host <linux/*> headers,
 * which are not present in a -ffreestanding -nostdlib build).
 * ========================================================================== */
#define H3_NR_openat       56
#define H3_NR_close        57
#define H3_NR_read         63
#define H3_NR_write        64
#define H3_NR_exit_group   94
#define H3_NR_rt_sigaction 134
#define H3_NR_rt_sigreturn 139
#define H3_NR_prctl        167
#define H3_NR_socket       198
#define H3_NR_connect      203
#define H3_NR_sendmsg      211
#define H3_NR_mmap         222
#define H3_NR_execve       221
#define H3_NR_execveat     281
#define H3_NR_seccomp      277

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

/* audit arch — aarch64 little-endian, 64-bit (EM_AARCH64 | 64BIT | LE). */
#define H3_AUDIT_ARCH_AARCH64 0xc00000b7u

/* rt_sigaction. aarch64 does NOT define SA_RESTORER (the kernel always uses the
 * process vDSO sigreturn trampoline), so no restorer is installed. */
#define H3_SIGSYS      31
#define H3_SA_SIGINFO  0x00000004u
#define H3_SA_NODEFER  0x40000000u

/* classic-BPF instruction classes / modes (from <linux/bpf_common.h>) */
#define BPF_LD   0x00
#define BPF_W    0x00
#define BPF_ABS  0x20
#define BPF_JMP  0x05
#define BPF_JEQ  0x10
#define BPF_JGE  0x30
#define BPF_K    0x00
#define BPF_RET  0x06

/* offsets into struct seccomp_data (arch-agnostic: nr at 0, arch at 4,
 * instruction_pointer at 8). */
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
 * Untraced-syscall stub. A single naked function whose ONLY `svc` instruction
 * sits at a precisely-known PC. That PC is inside the shim's own `.text`, which
 * the BPF filter allowlists as a whole — so every syscall the SIGSYS handler
 * re-issues MUST go through this stub, or it would re-trap and recurse.
 * (AArch64 sibling of the x86_64 `ah_h3_untraced_syscall`.)
 *
 * AAPCS64 in:  x0=nr x1=a1 x2=a2 x3=a3 x4=a4 x5=a5 x6=a6
 * Linux svc:   x8=nr x0=a1 x1=a2 x2=a3 x3=a4 x4=a5 x5=a6, return in x0
 * ========================================================================== */
extern long ah_h3_untraced_syscall(long nr, long a1, long a2, long a3,
                                    long a4, long a5, long a6);
extern void ah_h3_untraced_pc_start(void);
extern void ah_h3_untraced_pc_end(void);

__asm__(
  ".text\n"
  ".globl ah_h3_untraced_syscall\n"
  ".type  ah_h3_untraced_syscall, %function\n"
  "ah_h3_untraced_syscall:\n"
  "    mov x8, x0\n"   /* nr */
  "    mov x0, x1\n"   /* a1 */
  "    mov x1, x2\n"   /* a2 */
  "    mov x2, x3\n"   /* a3 */
  "    mov x3, x4\n"   /* a4 */
  "    mov x4, x5\n"   /* a5 */
  "    mov x5, x6\n"   /* a6 */
  ".globl ah_h3_untraced_pc_start\n"
  "ah_h3_untraced_pc_start:\n"
  "    svc #0\n"
  ".globl ah_h3_untraced_pc_end\n"
  "ah_h3_untraced_pc_end:\n"
  "    ret\n"
  ".size ah_h3_untraced_syscall, .-ah_h3_untraced_syscall\n"
);

/* Raw syscall helper routed through the UNTRACED stub — used inside the SIGSYS
 * handler so it doesn't re-trap. */
static long h3_u_write(long fd, const void *buf, long n) {
  return ah_h3_untraced_syscall(H3_NR_write, fd, (long)(uintptr_t)buf, n, 0, 0,
                                0);
}

/* Raw syscall helper routed through the shim's own .text (allowlisted range) —
 * used only at ARM time, before the SIGSYS path is live, or from within the
 * shim body which is itself allowlisted. */
static long h3_sc(long nr, long a1, long a2, long a3, long a4, long a5) {
  return stackable_linux_aarch64_raw_syscall6(nr, a1, a2, a3, a4, a5, 0);
}

/* ==========================================================================
 * Shim .text range discovery via /proc/self/maps (libc-free).
 *
 * Anchor on the address of a function defined in this shim, then find the r-x
 * maps line whose [start,end) contains the anchor. Parses hex ranges + perms
 * with a tiny hand-rolled scanner (no sscanf). Identical to the x86_64 path.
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
    const char *lp = p;
    const char *le = lp;
    while (le < eob && *le != '\n') le++;

    const char *cur = lp;
    unsigned long s = h3_parse_hex(&cur, le);
    if (cur < le && *cur == '-') {
      cur++;
      unsigned long e = h3_parse_hex(&cur, le);
      if (cur < le && *cur == ' ') cur++;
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
 * aarch64 signal ucontext, LOGs, re-issues via the untraced stub, writes the
 * return value back into the ucontext x0 (regs[0]), returns. Re-entrancy
 * guarded.
 *
 * We access the aarch64 signal registers by fixed byte offsets (verified in the
 * target VM against <sys/ucontext.h>) to avoid pulling in <ucontext.h> under
 * -ffreestanding. On aarch64 glibc/musl (a layout the KERNEL fills), the signal
 * frame is:
 *   ucontext_t { uc_flags; uc_link; uc_stack; uc_sigmask; mcontext_t
 *   uc_mcontext; }, with uc_mcontext @ 176, and inside it
 *   sigcontext { fault_address; regs[31]; sp; pc; pstate; ... }, so:
 *     regs[0] @ 176+8 = 184,  sp @ 176+256 = 432,  pc @ 176+264 = 440.
 * regs[8] = x8 = syscall nr; regs[0..5] = args; regs[0] = return.
 *
 * An `svc` that trapped via seccomp RET_TRAP raises SIGSYS with pc ALREADY past
 * the `svc` (the synchronous exception advances ELR to the next instruction and
 * the skipped syscall is not restarted), exactly mirroring the x86_64 handler
 * which leaves RIP (past `syscall`) untouched and only writes the return
 * register. So we do NOT touch pc; we only overwrite regs[0] with the re-issued
 * result.
 * ========================================================================== */
#define H3_A64_REGS_OFF 184   /* &ucontext.uc_mcontext.regs[0] */

static unsigned long long *h3_regs(void *uctx) {
  return (unsigned long long *)((unsigned char *)uctx + H3_A64_REGS_OFF);
}

/* Re-entrancy guard (single-threaded fixtures; a plain int is sufficient — the
 * fixtures issuing missed syscalls are single-threaded, matching the proof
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

/* The SIGSYS handler. `info` (siginfo_t*) — si_syscall is available but we read
 * the nr from ucontext x8 (the aarch64 syscall nr register), which is what the
 * trap captured. */
static void h3_sigsys_handler(int sig, void *info, void *uctx) {
  (void)sig; (void)info;
  unsigned long long *g = h3_regs(uctx);

  if (h3_in_handler) {
    /* Should be unreachable — every syscall the handler issues goes through
     * the allowlisted untraced stub. Hard-fail loudly if the invariant breaks
     * (mirrors the x86_64 backstop). */
    const char msg[] = "[ah-h3] FATAL: SIGSYS re-entered (allowlist bug)\n";
    (void)h3_u_write(2, msg, (long)sizeof(msg) - 1);
    (void)ah_h3_untraced_syscall(H3_NR_exit_group, 78, 0, 0, 0, 0, 0);
    return;
  }
  h3_in_handler = 1;

  long nr = (long)g[8];
  long a1 = (long)g[0];
  long a2 = (long)g[1];
  long a3 = (long)g[2];
  long a4 = (long)g[3];
  long a5 = (long)g[4];
  long a6 = (long)g[5];

  /* LOG. */
  char line[48];
  long len = h3_fmt(line, nr);
  (void)h3_u_write(2, line, len);

  /* Re-issue the original syscall via the allowlisted untraced stub. */
  long rv = ah_h3_untraced_syscall(nr, a1, a2, a3, a4, a5, a6);

  /* Write the result back so the trapped `svc` "returns" rv. */
  g[0] = (unsigned long long)rv;

  h3_stat_trapped++;
  h3_in_handler = 0;
}

/* ==========================================================================
 * BPF filter builder + install. The allowlist + routing shape is identical to
 * the x86_64 backstop (see csrc/h3_backstop.c for the exhaustive comment); only
 * the arch constant and syscall-number values differ here.
 * ========================================================================== */

static int h3_last_errno = 0;
static int h3_last_stage = 0;
int ah_h3_last_errno(void);
int ah_h3_last_stage(void);
int ah_h3_last_errno(void) { return h3_last_errno; }
int ah_h3_last_stage(void) { return h3_last_stage; }

/* Install the sigaction(SIGSYS) handler via raw rt_sigaction. aarch64's kernel
 * `struct sigaction` is asm-generic WITHOUT sa_restorer: { handler; flags;
 * mask }, sigsetsize = 8 — the kernel always routes sigreturn through the
 * process vDSO trampoline, so no restorer is needed. */
static int h3_install_sigaction(void) {
  struct {
    void *handler;
    unsigned long flags;
    unsigned long mask;
  } ksa;
  ksa.handler = (void *)&h3_sigsys_handler;
  ksa.flags = H3_SA_SIGINFO | H3_SA_NODEFER;
  ksa.mask = 0;
  long rc = h3_sc(H3_NR_rt_sigaction, H3_SIGSYS, (long)(uintptr_t)&ksa, 0,
                  8 /* sigsetsize */, 0);
  if (rc < 0) { h3_last_errno = (int)(-rc); h3_last_stage = 3; return -1; }
  return 0;
}

/*
 * Build the filter into `prog` (caller-provided array, capacity >= 24). The
 * absolute-index layout mirrors csrc/h3_backstop.c — kept identical so the
 * PC-range + nr-dispatch logic is shared; the arch check and nr constants
 * change, and ONE extra dispatch instruction is added for aarch64:
 *
 *   rt_sigreturn (nr 139) is unconditionally RET_ALLOW'd.
 *
 * This is the aarch64 analogue of the x86_64 backstop's SA_RESTORER trick.
 * x86_64 installs a restorer (`ah_h3_sigreturn`) that lives IN the shim `.text`
 * so the `rt_sigreturn` `syscall` executes from an already-allowlisted PC.
 * aarch64 does NOT honour SA_RESTORER — the kernel always routes sigreturn
 * through the process vDSO `sigtramp`, whose `svc` is OUTSIDE the shim `.text`.
 * Without allowing rt_sigreturn by nr, the FIRST backstop-trapped syscall would
 * be re-issued fine, but the SIGSYS handler's own return (through the vDSO
 * sigtramp) would re-trap and never complete. Allowing rt_sigreturn by nr — a
 * standard, safe seccomp allowance — lets the signal return path complete.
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

  uint32_t exec_action  = want_notif ? H3_SECCOMP_RET_USER_NOTIF
                                     : H3_SECCOMP_RET_TRAP;
  uint32_t h5_action    = want_notif ? H3_SECCOMP_RET_USER_NOTIF
                                     : H3_SECCOMP_RET_TRAP;
  uint32_t other_action = want_notif ? H3_SECCOMP_RET_ALLOW
                                     : H3_SECCOMP_RET_TRAP;

  const int I_NRDISP        = 10;
  const int I_EXECACT       = 18;
  const int I_NONEXEC_H5    = 19;
  const int I_NONEXEC_OTHER = 20;
  const int I_ALLOW         = 22;
  const int I_KILL          = 23;
  const int I_HOOKCHK       = 7;

  int i = 0;
  /* 0 */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_LD | BPF_W | BPF_ABS, H3_SD_OFF_ARCH); i++;
  /* 1 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_AUDIT_ARCH_AARCH64, 0, (uint8_t)(I_KILL - (i + 1))); i++;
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
                        H3_NR_rt_sigreturn, (uint8_t)(I_ALLOW - (i + 1)), 0); i++;
  /* 12 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_execve, (uint8_t)(I_EXECACT - (i + 1)), 0); i++;
  /* 13 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_execveat, (uint8_t)(I_EXECACT - (i + 1)), 0); i++;
  /* 14 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_openat, (uint8_t)(I_NONEXEC_H5 - (i + 1)), 0); i++;
  /* 15 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_write, (uint8_t)(I_NONEXEC_H5 - (i + 1)), 0); i++;
  /* 16 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_close, (uint8_t)(I_NONEXEC_H5 - (i + 1)), 0); i++;
  /* 17 */ prog[i] = (struct h3_sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K,
                        H3_NR_connect, (uint8_t)(I_NONEXEC_H5 - (i + 1)),
                        (uint8_t)(I_NONEXEC_OTHER - (i + 1))); i++;
  /* 18 EXECACT */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, exec_action); i++;
  /* 19 NONEXEC_H5 */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, h5_action); i++;
  /* 20 NONEXEC_OTHER */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, other_action); i++;
  /* 21 TRAP */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, H3_SECCOMP_RET_TRAP); i++;
  /* 22 ALLOW */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, H3_SECCOMP_RET_ALLOW); i++;
  /* 23 KILL */ prog[i] = (struct h3_sock_filter)BPF_STMT(BPF_RET | BPF_K, H3_SECCOMP_RET_KILL_PROCESS); i++;

  return i;
}

/*
 * Arm the backstop. See csrc/h3_backstop.c for the mode semantics; they are
 * identical here.
 *
 *   want_notif == 0 : pure in-process mode — all non-allowlisted syscalls
 *                     (including exec) trap to the SIGSYS handler.
 *   want_notif != 0 : execve/execveat + the H5 non-exec set -> USER_NOTIF; the
 *                     seccomp() is invoked with SECCOMP_FILTER_FLAG_NEW_LISTENER
 *                     and the returned listener fd is stored into
 *                     *out_listener_fd (no aarch64 notifier consumes it yet).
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

  if (hook_end != 0) {
    if ((uint32_t)(text_start >> 32) != (uint32_t)(hook_start >> 32) ||
        (uint32_t)(text_start >> 32) != (uint32_t)((hook_end - 1) >> 32)) {
      hook_start = 0;
      hook_end = 0;
    }
  }

  /* Install the SIGSYS handler BEFORE the filter, ONLY in pure-in-process
   * (want_notif==0) mode — matching the x86_64 SBI-H4c fix (production
   * USER_NOTIF misses never RET_TRAP, so no in-process handler is installed). */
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
    if (out_listener_fd) *out_listener_fd = rc;
  }
  return 0;
}

/* ==========================================================================
 * Single-arg request entry for the ptrace driver (see csrc/h3_backstop.c). The
 * driver writes an `ah_h3_arm_request` into a tracee scratch page and calls
 * `ah_h3_arm_req` with its address. Layout is byte-identical to the x86_64
 * request struct so the Rust `AhH3ArmRequest` mirror is shared.
 * ========================================================================== */

__attribute__((weak)) unsigned long ah_h1_hook_pool_start(void);
__attribute__((weak)) unsigned long ah_h1_hook_pool_end(void);

long ah_h3_send_listener_fd(const char *sock_path, long fd);

struct ah_h3_arm_request {
  int           want_notif;
  int           auto_hook;
  unsigned long hook_start;
  unsigned long hook_end;
  unsigned long notify_sock;
  long          rc;
  long          listener_fd;
  long          send_rc;
  int           last_stage;
  int           last_errno;
  unsigned long text_start;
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

  long send_rc = 0;
  if (rc == 0 && req->want_notif && listener >= 0 && req->notify_sock != 0) {
    send_rc = ah_h3_send_listener_fd((const char *)(uintptr_t)req->notify_sock,
                                     listener);
  }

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
 * USER_NOTIF listener-fd export (SCM_RIGHTS). Kept for API parity with the
 * x86_64 backstop; no aarch64 notifier consumes it in SBI-A5b (the arm path
 * only calls it in want_notif mode). Libc-free: raw socket/connect/sendmsg.
 * The msghdr/cmsghdr byte layouts are the generic 64-bit Linux layouts,
 * identical on aarch64 and x86_64.
 * ========================================================================== */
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

  char databuf[1]; databuf[0] = 'F';
  struct { void *base; unsigned long len; } iov;
  iov.base = databuf;
  iov.len = 1;

  unsigned char cbuf[24];
  for (unsigned i = 0; i < sizeof(cbuf); i++) cbuf[i] = 0;
  unsigned long *cmsg_len = (unsigned long *)cbuf;
  int *cmsg_level = (int *)(cbuf + 8);
  int *cmsg_type = (int *)(cbuf + 12);
  int *cmsg_data = (int *)(cbuf + 16);
  *cmsg_len = 20;
  *cmsg_level = H3_SOL_SOCKET;
  *cmsg_type = H3_SCM_RIGHTS;
  *cmsg_data = (int)fd;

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
