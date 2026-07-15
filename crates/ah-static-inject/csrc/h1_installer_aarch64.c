/* h1_installer_aarch64.c — SBI-A5a in-tracee installer (aarch64 exec-route).
 *
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AArch64 sibling of h1_installer.c, bounded to the SBI-A5a scope: the
 * scan → body-patch → in-tracee EXEC-ROUTE core. It DRIVES the vendored A64
 * body-patch primitives (stackable_linux_bodypatch_aarch64.c) and installs a
 * per-site hook that rewrites `execve`/`execveat` to the `ah agent record
 * --passthrough` form, mirroring the proven x86_64 hybrid.
 *
 * Explicitly OUT OF SCOPE here (kept x86_64-only for now): the H3 seccomp
 * backstop, the H5 file/connect/sudo-broker non-exec policies, and the AgentFS
 * SSZ client. This file therefore ports ONLY:
 *   - the exec route policy (`ah_h2_exec_policy`): render the command, issue the
 *     AllowlistMatchConsume RPC, and on route re-exec the Route argv; and
 *   - the installer (`ah_h1_install`): measure the relocatable tail, emit the
 *     A64 hook stub, and body-patch the site with the 16-byte abs jump.
 *
 * The in-tracee hook stub is hand-written A64 machine code (the crux of the
 * port): the syscall ABI is nr in x8, args x0..x5, return x0; the patched site
 * is `movz x8,#nr; svc #0`. The stub captures the live exec args, calls the
 * route policy under an AAPCS64 frame, and on a Local/miss re-issues the
 * original `movz x8,#nr; svc #0` (passthrough) then replays the relocated
 * post-syscall tail and branches back into the target.
 *
 * Everything uses raw syscalls (stackable_linux_aarch64_raw_syscall6) so it is
 * safe in a libc-less static-pie tracee and keeps the shim zero-DT_NEEDED.
 */

#include <stdint.h>
#include <stddef.h>
#include <sys/mman.h>

/* From stackable_linux_bodypatch_aarch64.c (vendored A64 primitives). */
extern long stackable_linux_aarch64_raw_syscall6(long nr, long a1, long a2,
                                                 long a3, long a4, long a5,
                                                 long a6);

/* aarch64 (asm-generic) syscall numbers used by the exec-route policy. */
#define AH_NR_read       63
#define AH_NR_write      64
#define AH_NR_close      57
#define AH_NR_mmap       222
#define AH_NR_socket     198
#define AH_NR_connect    203
#define AH_NR_setsockopt 208
#define AH_NR_execve     221
#define AH_NR_execveat   281

#define AH_AF_UNIX       1
#define AH_SOCK_STREAM   1
#define AH_SOL_SOCKET    1
#define AH_SO_RCVTIMEO   20
#define AH_SO_SNDTIMEO   21

/* memcpy is provided by h1_freestanding.c (also linked into the shim). */
extern void *memcpy(void *dst, const void *src, size_t n);

static long ah_sc1(long nr, long a) {
  return stackable_linux_aarch64_raw_syscall6(nr, a, 0, 0, 0, 0, 0);
}
static long ah_sc3(long nr, long a, long b, long c) {
  return stackable_linux_aarch64_raw_syscall6(nr, a, b, c, 0, 0, 0);
}

static unsigned long ah_strlen(const char *s) {
  unsigned long n = 0;
  while (s && s[n]) n++;
  return n;
}

/* A `char*` NULL-terminated vector length (argv / envp). */
static unsigned long ah_veclen(char *const *v) {
  unsigned long n = 0;
  if (!v) return 0;
  while (v[n]) n++;
  return n;
}

/* Compare env entry `e` ("KEY=VALUE") against `key`; on match return the value
 * pointer (past the '='), else NULL. */
static const char *ah_env_match(const char *e, const char *key) {
  unsigned long i = 0;
  while (key[i]) {
    if (e[i] != key[i]) return (const char *)0;
    i++;
  }
  if (e[i] != '=') return (const char *)0;
  return e + i + 1;
}

/* Look up `key` in the exec's own envp vector; NULL if absent. */
static const char *ah_env_lookup(char *const *envp, const char *key) {
  if (!envp) return (const char *)0;
  for (unsigned long i = 0; envp[i]; i++) {
    const char *v = ah_env_match(envp[i], key);
    if (v) return v;
  }
  return (const char *)0;
}

/* A tiny bump arena over an anonymous mmap page-run (no libc malloc). */
struct ah_arena {
  unsigned char *base;
  unsigned long  off;
  unsigned long  cap;
};

static int ah_arena_init(struct ah_arena *a, unsigned long cap) {
  cap = (cap + 4095UL) & ~4095UL;
  long m = stackable_linux_aarch64_raw_syscall6(
      AH_NR_mmap, 0, (long)cap, PROT_READ | PROT_WRITE,
      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (m < 0) return 0;
  a->base = (unsigned char *)(uintptr_t)m;
  a->off = 0;
  a->cap = cap;
  return 1;
}

static void *ah_arena_alloc(struct ah_arena *a, unsigned long n) {
  unsigned long o = (a->off + 7UL) & ~7UL;
  if (o + n > a->cap) return (void *)0;
  a->off = o + n;
  return a->base + o;
}

/* Whether byte `b` is in render_cmd_string's "safe" set [A-Za-z0-9_-./]. */
static int ah_safe_byte(unsigned char b) {
  return (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') ||
         (b >= '0' && b <= '9') || b == '_' || b == '-' || b == '.' || b == '/';
}

/* Append one shell-escaped argument (mirrors shell_escape_bytes). */
static int ah_append_escaped(char *out, unsigned long *len, unsigned long cap,
                             const char *arg) {
  unsigned long n = ah_strlen(arg);
  int all_safe = (n > 0);
  for (unsigned long i = 0; i < n; i++) {
    if (!ah_safe_byte((unsigned char)arg[i])) { all_safe = 0; break; }
  }
#define AH_PUT(ch) do { if (*len >= cap) return 0; out[(*len)++] = (ch); } while (0)
  if (n == 0) {
    AH_PUT('\''); AH_PUT('\'');
    return 1;
  }
  if (all_safe) {
    for (unsigned long i = 0; i < n; i++) AH_PUT(arg[i]);
    return 1;
  }
  AH_PUT('\'');
  for (unsigned long i = 0; i < n; i++) {
    if (arg[i] == '\'') {
      AH_PUT('\''); AH_PUT('\\'); AH_PUT('\''); AH_PUT('\'');
    } else {
      AH_PUT(arg[i]);
    }
  }
  AH_PUT('\'');
  return 1;
#undef AH_PUT
}

/* Render the command string like render_cmd_string over
 * [program, argv[1], argv[2], ...]. */
static char *ah_render_cmd(struct ah_arena *a, const char *program,
                           char *const *argv, unsigned long *out_len) {
  unsigned long argc = ah_veclen(argv);
  unsigned long budget = ah_strlen(program) * 4 + 4;
  for (unsigned long i = 1; i < argc; i++) budget += ah_strlen(argv[i]) * 4 + 4;
  budget += argc + 8;
  char *buf = (char *)ah_arena_alloc(a, budget + 1);
  if (!buf) return (char *)0;
  unsigned long len = 0;
  if (!ah_append_escaped(buf, &len, budget, program)) return (char *)0;
  for (unsigned long i = 1; i < argc; i++) {
    if (len >= budget) return (char *)0;
    buf[len++] = ' ';
    if (!ah_append_escaped(buf, &len, budget, argv[i])) return (char *)0;
  }
  buf[len] = '\0';
  if (out_len) *out_len = len;
  return buf;
}

/* Build an AF_UNIX sockaddr for `path` into `sa` (108-byte sun_path). */
static unsigned long ah_build_sockaddr_un(unsigned char *sa, const char *path) {
  unsigned long plen = ah_strlen(path);
  if (plen >= 108) return 0;
  sa[0] = AH_AF_UNIX & 0xff;
  sa[1] = (AH_AF_UNIX >> 8) & 0xff;
  for (unsigned long i = 0; i < plen; i++) sa[2 + i] = (unsigned char)path[i];
  sa[2 + plen] = 0;
  return 2 + plen + 1;
}

/* Issue the AllowlistMatchConsume RPC. Returns 1 = route, 0 = local. Wire
 * format is byte-identical to the x86_64 h1_installer.c (SSZ over 4-byte LE
 * length prefixes). */
static int ah_allowlist_route(struct ah_arena *a, const char *sock_path,
                              const char *cmd, unsigned long cmd_len) {
  if (!sock_path || !sock_path[0]) return 0; /* fail-safe Local */

  long fd = stackable_linux_aarch64_raw_syscall6(AH_NR_socket, AH_AF_UNIX,
                                                 AH_SOCK_STREAM, 0, 0, 0, 0);
  if (fd < 0) return 0;

  int route = 0;

  long tv[2]; tv[0] = 0; tv[1] = 500000; /* 500ms send/recv timeout */
  (void)stackable_linux_aarch64_raw_syscall6(
      AH_NR_setsockopt, fd, AH_SOL_SOCKET, AH_SO_RCVTIMEO,
      (long)(uintptr_t)tv, (long)sizeof(tv), 0);
  (void)stackable_linux_aarch64_raw_syscall6(
      AH_NR_setsockopt, fd, AH_SOL_SOCKET, AH_SO_SNDTIMEO,
      (long)(uintptr_t)tv, (long)sizeof(tv), 0);

  unsigned char *sa = (unsigned char *)ah_arena_alloc(a, 128);
  if (!sa) goto done;
  unsigned long sa_len = ah_build_sockaddr_un(sa, sock_path);
  if (sa_len == 0) goto done;
  if (stackable_linux_aarch64_raw_syscall6(AH_NR_connect, fd,
                                           (long)(uintptr_t)sa, (long)sa_len,
                                           0, 0, 0) < 0)
    goto done;

  /* SSZ request body: 0x06 || u32 LE 4 || command. */
  unsigned long body_len = 1 + 4 + cmd_len;
  unsigned char *msg = (unsigned char *)ah_arena_alloc(a, 4 + body_len);
  if (!msg) goto done;
  msg[0] = (unsigned char)(body_len & 0xff);
  msg[1] = (unsigned char)((body_len >> 8) & 0xff);
  msg[2] = (unsigned char)((body_len >> 16) & 0xff);
  msg[3] = (unsigned char)((body_len >> 24) & 0xff);
  msg[4] = 0x06;              /* union selector: AllowlistMatchConsume */
  msg[5] = 0x04; msg[6] = 0x00; msg[7] = 0x00; msg[8] = 0x00; /* offset=4 */
  for (unsigned long i = 0; i < cmd_len; i++) msg[9 + i] = (unsigned char)cmd[i];

  {
    unsigned long total = 4 + body_len, sent = 0;
    while (sent < total) {
      long w = ah_sc3(AH_NR_write, fd, (long)(uintptr_t)(msg + sent),
                      (long)(total - sent));
      if (w <= 0) goto done;
      sent += (unsigned long)w;
    }
  }

  {
    unsigned char lenbuf[4];
    unsigned long got = 0;
    while (got < 4) {
      long r = ah_sc3(AH_NR_read, fd, (long)(uintptr_t)(lenbuf + got),
                      (long)(4 - got));
      if (r <= 0) goto done;
      got += (unsigned long)r;
    }
    unsigned long rlen = (unsigned long)lenbuf[0] |
                         ((unsigned long)lenbuf[1] << 8) |
                         ((unsigned long)lenbuf[2] << 16) |
                         ((unsigned long)lenbuf[3] << 24);
    if (rlen < 2 || rlen > 64 * 1024) goto done;
    unsigned char *rbuf = (unsigned char *)ah_arena_alloc(a, rlen);
    if (!rbuf) goto done;
    got = 0;
    while (got < rlen) {
      long r = ah_sc3(AH_NR_read, fd, (long)(uintptr_t)(rbuf + got),
                      (long)(rlen - got));
      if (r <= 0) goto done;
      got += (unsigned long)r;
    }
    if (rbuf[0] == 0x02 && rbuf[1] != 0) route = 1;
  }

done:
  (void)ah_sc1(AH_NR_close, fd);
  return route;
}

/* Build the Route argv and re-issue execve. Does not return on success. */
static void ah_exec_route(struct ah_arena *a, const char *ah_path,
                          const char *sess, const char *headless,
                          const char *parent, const char *cmd,
                          const char *program, char *const *argv,
                          char *const *envp) {
  unsigned long argc = ah_veclen(argv);

  unsigned long slots = 8;
  if (headless && headless[0]) slots += 1;
  if (parent && parent[0]) slots += 2;
  slots += 1;              /* -- */
  slots += 1;              /* program */
  if (argc > 1) slots += argc - 1;

  char **nargv = (char **)ah_arena_alloc(a, (slots + 1) * sizeof(char *));
  if (!nargv) return;
  unsigned long k = 0;
  nargv[k++] = (char *)ah_path;
  nargv[k++] = (char *)"agent";
  nargv[k++] = (char *)"record";
  nargv[k++] = (char *)"--passthrough";
  nargv[k++] = (char *)"--cmd";
  nargv[k++] = (char *)cmd;
  nargv[k++] = (char *)"--session-socket";
  nargv[k++] = (char *)sess;
  if (headless && headless[0]) nargv[k++] = (char *)"--headless";
  if (parent && parent[0]) {
    nargv[k++] = (char *)"--parent-recorder-socket";
    nargv[k++] = (char *)parent;
  }
  nargv[k++] = (char *)"--";
  nargv[k++] = (char *)program;
  for (unsigned long i = 1; i < argc; i++) nargv[k++] = argv[i];
  nargv[k] = (char *)0;

  (void)stackable_linux_aarch64_raw_syscall6(
      AH_NR_execve, (long)(uintptr_t)ah_path, (long)(uintptr_t)nargv,
      (long)(uintptr_t)envp, 0, 0, 0);
  /* execve only returns on failure — fall back to passthrough (caller). */
}

/* Basename of `path` (past the last '/'). */
static const char *ah_basename(const char *path) {
  const char *b = path;
  for (const char *p = path; *p; p++) {
    if (*p == '/') b = p + 1;
  }
  return b;
}

/* Whether `argv0` names a known elevation binary (basename `sudo`). */
static int ah_is_elevation_binary(const char *argv0) {
  if (!argv0) return 0;
  const char *b = ah_basename(argv0);
  return b[0] == 's' && b[1] == 'u' && b[2] == 'd' && b[3] == 'o' && b[4] == 0;
}

/* Whether env value `v` is truthy (present + not "0"/"false"). */
static int ah_is_truthy(const char *v) {
  if (!v || !v[0]) return 0;
  if (v[0] == '0' && v[1] == 0) return 0;
  if ((v[0] == 'f' || v[0] == 'F') && (v[1] == 'a' || v[1] == 'A') &&
      (v[2] == 'l' || v[2] == 'L') && (v[3] == 's' || v[3] == 'S') &&
      (v[4] == 'e' || v[4] == 'E') && v[5] == 0)
    return 0;
  return 1;
}

/* Build the sudo-broker argv/envp and re-issue execve (SBI-H5 folded into the
 * exec policy, mirrors SudoInterceptConfig::rewrite). */
static void ah_exec_sudo_broker(struct ah_arena *a, const char *broker_client,
                                char *const *argv, char *const *envp) {
  unsigned long argc = ah_veclen(argv);
  unsigned long slots = 2 + (argc > 1 ? argc - 1 : 0);
  char **nargv = (char **)ah_arena_alloc(a, (slots + 1) * sizeof(char *));
  if (!nargv) return;
  unsigned long k = 0;
  nargv[k++] = (char *)broker_client;
  nargv[k++] = (char *)"client";
  for (unsigned long i = 1; i < argc; i++) nargv[k++] = argv[i];
  nargv[k] = (char *)0;

  unsigned long envc = ah_veclen(envp);
  char **nenvp = (char **)ah_arena_alloc(a, (envc + 2) * sizeof(char *));
  if (!nenvp) return;
  unsigned long e = 0;
  for (unsigned long i = 0; i < envc; i++) {
    if (ah_env_match(envp[i], "AH_SUDO_INTERCEPT_SKIP")) continue;
    nenvp[e++] = envp[i];
  }
  nenvp[e++] = (char *)"AH_SUDO_INTERCEPT_SKIP=1";
  nenvp[e] = (char *)0;

  (void)stackable_linux_aarch64_raw_syscall6(
      AH_NR_execve, (long)(uintptr_t)broker_client, (long)(uintptr_t)nargv,
      (long)(uintptr_t)nenvp, 0, 0, 0);
  /* execve only returns on failure — fall back to passthrough (caller). */
}

/* The in-tracee EXEC policy called from the per-site hook stub for
 * execve/execveat. `nr` is the exec syscall number (221 / 281). The remaining
 * args are the LIVE syscall registers at the site:
 *   execve   (221): x0=pathname x1=argv x2=envp
 *   execveat (281): x0=dirfd x1=pathname x2=argv x3=envp
 * On route==true this re-issues execve with the Route argv and never returns;
 * otherwise it returns so the stub passes through the original exec. */
long ah_h2_exec_policy(long nr, long a1, long a2, long a3, long a4);
long ah_h2_exec_policy(long nr, long a1, long a2, long a3, long a4) {
  const char *program;
  char *const *argv;
  char *const *envp;
  if (nr == AH_NR_execveat) {
    program = (const char *)(uintptr_t)a2;
    argv    = (char *const *)(uintptr_t)a3;
    envp    = (char *const *)(uintptr_t)a4;
  } else {
    program = (const char *)(uintptr_t)a1;
    argv    = (char *const *)(uintptr_t)a2;
    envp    = (char *const *)(uintptr_t)a3;
  }
  if (!program) return 0;

  struct ah_arena arena;
  if (!ah_arena_init(&arena, 1 << 16)) return 0; /* 64 KiB scratch */

  /* SBI-H5 sudo interposition FIRST (gated exactly like the shim). */
  if (ah_is_elevation_binary(program) &&
      !ah_is_truthy(ah_env_lookup(envp, "AH_SUDO_INTERCEPT_SKIP")) &&
      ah_is_truthy(ah_env_lookup(envp, "AH_SUDO_INTERCEPT"))) {
    const char *sudo_sock = ah_env_lookup(envp, "AH_SUDO_SOCKET");
    const char *broker    = ah_env_lookup(envp, "AH_SUDO_BROKER_CLIENT");
    if (sudo_sock && sudo_sock[0] && broker && broker[0]) {
      ah_exec_sudo_broker(&arena, broker, argv, envp);
      return 0;
    }
  }

  const char *sock  = ah_env_lookup(envp, "AH_CMDTRACE_ALLOWLIST_SOCKET");
  const char *sess  = ah_env_lookup(envp, "AH_CMDTRACE_SESSION_SOCKET");
  const char *ahb   = ah_env_lookup(envp, "AH_CMDTRACE_AH_PATH");
  const char *hdl   = ah_env_lookup(envp, "AH_REMOTE_COMMAND_EXEC_SOCKET");
  const char *par   = ah_env_lookup(envp, "AH_CMDTRACE_PARENT_SOCKET");
  if (!ahb) ahb = "ah";

  unsigned long cmd_len = 0;
  char *cmd = ah_render_cmd(&arena, program, argv, &cmd_len);
  if (!cmd) return 0;

  if (!ah_allowlist_route(&arena, sock, cmd, cmd_len)) return 0;
  if (!sess || !sess[0]) return 0;

  ah_exec_route(&arena, ahb, sess, hdl, par, cmd, program, argv, envp);
  return 0;
}

/* ==========================================================================
 * Installer — measure tail, emit A64 hook stub, body-patch the site.
 * ========================================================================== */

/* aarch64 patch/trampoline result structs (original[16] on A64). */
struct stackable_linux_patch_result {
  int diagnostic;
  int stage;
  int os_errno;
  int patch_live;
  int restore_captured;
  unsigned long target;
  unsigned long replacement;
  unsigned long patch_size;
  unsigned char original[16];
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
extern int stackable_linux_aarch64_patch_absolute_jump_tx(
    void *target, void *replacement, int capture_restore,
    struct stackable_linux_patch_result *out);
extern int stackable_linux_aarch64_measure_original_trampoline(
    void *target, unsigned long min_patch_len, unsigned long max_scan,
    struct stackable_linux_trampoline_result *out);
extern int stackable_linux_aarch64_relocate_window(unsigned char *tramp,
                                                   uintptr_t orig_addr,
                                                   uintptr_t tramp_addr,
                                                   size_t copied);

#define AH_H1_MAX_SITES 64

/* The classified A64 syscall stub prologue is `movz x8,#nr; svc #0` (8 bytes).
 * The 16-byte abs jump overruns into the post-syscall tail. */
#define AH_H1_STUB_PROLOGUE 8
/* AArch64 absolute jump patch width (ldr x16,#8; br x16; .quad). */
#define AH_H1_PATCH_MIN 16

struct ah_h1_site_req {
  unsigned long site_addr;   /* prologue start to patch (movz x8,#nr) */
  long          nr;          /* syscall number */
};

struct ah_h1_request {
  unsigned int          site_count;
  unsigned int          patched_count;   /* out */
  long                  last_diagnostic; /* out */
  struct ah_h1_site_req sites[AH_H1_MAX_SITES];
};

/* Shared hook-page pool: one up-front RWX region so every stub's PC lies in a
 * single contiguous range (mirrors the x86_64 pool; the future A64 backstop can
 * allowlist it). Sized for AH_H1_MAX_SITES stubs at up to 4 KiB each. */
static unsigned char *ah_h1_hook_pool = (unsigned char *)0;
static unsigned long  ah_h1_hook_pool_off = 0;
static unsigned long  ah_h1_hook_pool_cap = 0;

unsigned long ah_h1_hook_pool_start(void);
unsigned long ah_h1_hook_pool_end(void);
unsigned long ah_h1_hook_pool_start(void) {
  return (unsigned long)(uintptr_t)ah_h1_hook_pool;
}
unsigned long ah_h1_hook_pool_end(void) {
  if (!ah_h1_hook_pool) return 0;
  return (unsigned long)(uintptr_t)ah_h1_hook_pool + ah_h1_hook_pool_cap;
}

static unsigned char *ah_h1_hook_pool_alloc(void) {
  if (!ah_h1_hook_pool) {
    ah_h1_hook_pool_cap = (unsigned long)AH_H1_MAX_SITES * 4096UL;
    long mapped = stackable_linux_aarch64_raw_syscall6(
        AH_NR_mmap, 0, (long)ah_h1_hook_pool_cap,
        PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mapped < 0) return (unsigned char *)0;
    ah_h1_hook_pool = (unsigned char *)(uintptr_t)mapped;
    ah_h1_hook_pool_off = 0;
  }
  if (ah_h1_hook_pool_off + 4096 > ah_h1_hook_pool_cap) return (unsigned char *)0;
  unsigned char *slot = ah_h1_hook_pool + ah_h1_hook_pool_off;
  ah_h1_hook_pool_off += 4096;
  return slot;
}

/* Emit one 32-bit A64 instruction word and advance. */
static void ah_emit_w(unsigned char **p, uint32_t w) {
  memcpy(*p, &w, 4);
  *p += 4;
}

/* Emit `movz/movk` sequence loading a 64-bit constant into register `reg`
 * (4 words). */
static void ah_emit_movabs(unsigned char **p, unsigned reg, uint64_t val) {
  ah_emit_w(p, 0xD2800000u | (((uint32_t)(val & 0xFFFF)) << 5) | reg);
  ah_emit_w(p, 0xF2800000u | (1u << 21) |
                   (((uint32_t)((val >> 16) & 0xFFFF)) << 5) | reg);
  ah_emit_w(p, 0xF2800000u | (2u << 21) |
                   (((uint32_t)((val >> 32) & 0xFFFF)) << 5) | reg);
  ah_emit_w(p, 0xF2800000u | (3u << 21) |
                   (((uint32_t)((val >> 48) & 0xFFFF)) << 5) | reg);
}

#define AH_HOOK_LOG   0   /* passthrough (re-issue + tail + branch back) */
#define AH_HOOK_EXEC  1   /* exec route policy (execve/execveat) */

/*
 * Per-site A64 hook stub, emitted at run time into an RX(W) pool page.
 *
 * EXEC (policy_kind == AH_HOOK_EXEC):
 *   stp x29,x30,[sp,#-64]!        ; frame
 *   mov x29,sp
 *   stp x0,x1,[sp,#16]           ; save orig exec args (x0=path,x1=argv)
 *   str x2,[sp,#32]             ; save orig x2 (envp)
 *   mov x3,x2 ; mov x2,x1 ; mov x1,x0 ; movz x0,#nr ; movz x4,#0   ; AAPCS args
 *   movabs x16,<policy> ; blr x16                                   ; call policy
 *   ldp x0,x1,[sp,#16] ; ldr x2,[sp,#32]                            ; restore args
 *   movz x8,#nr ; svc #0                                            ; PASSTHROUGH
 *   ldp x29,x30,[sp],#64
 *   <relocated tail>
 *   movabs x16,<site+patch_len> ; br x16
 *
 * PASSTHROUGH (policy_kind == AH_HOOK_LOG):
 *   movz x8,#nr ; svc #0 ; <relocated tail> ; movabs x16,<back> ; br x16
 *
 * On the EXEC route path the policy execve's and never returns; on Local/miss it
 * returns and the passthrough re-issues the original syscall. Returns the hook
 * entry or NULL.
 */
static unsigned char *ah_h1_emit_stub_hook(unsigned long site, long nr,
                                           const unsigned char *tail,
                                           unsigned long tail_len,
                                           unsigned long patch_len,
                                           unsigned long policy_fn,
                                           int policy_kind) {
  unsigned char *page = ah_h1_hook_pool_alloc();
  if (page == (unsigned char *)0) return (unsigned char *)0;

  unsigned char *p = page;
  uint32_t nrw = (uint32_t)nr & 0xFFFF;

  if (policy_kind == AH_HOOK_EXEC) {
    ah_emit_w(&p, 0xA9BC7BFDu);                 /* stp x29,x30,[sp,#-64]! */
    ah_emit_w(&p, 0x910003FDu);                 /* mov x29,sp */
    ah_emit_w(&p, 0xA90107E0u);                 /* stp x0,x1,[sp,#16] */
    ah_emit_w(&p, 0xF90013E2u);                 /* str x2,[sp,#32] */
    ah_emit_w(&p, 0xAA0203E3u);                 /* mov x3,x2 (arg3 = envp) */
    ah_emit_w(&p, 0xAA0103E2u);                 /* mov x2,x1 (arg2 = argv) */
    ah_emit_w(&p, 0xAA0003E1u);                 /* mov x1,x0 (arg1 = path) */
    ah_emit_w(&p, 0xD2800000u | (nrw << 5) | 0);/* movz x0,#nr (arg0) */
    ah_emit_w(&p, 0xD2800004u);                 /* movz x4,#0 (arg4) */
    ah_emit_movabs(&p, 16, (uint64_t)policy_fn);
    ah_emit_w(&p, 0xD63F0200u);                 /* blr x16 */
    ah_emit_w(&p, 0xA94107E0u);                 /* ldp x0,x1,[sp,#16] */
    ah_emit_w(&p, 0xF94013E2u);                 /* ldr x2,[sp,#32] */
    ah_emit_w(&p, 0xD2800000u | (nrw << 5) | 8);/* movz x8,#nr */
    ah_emit_w(&p, 0xD4000001u);                 /* svc #0 (passthrough) */
    ah_emit_w(&p, 0xA8C47BFDu);                 /* ldp x29,x30,[sp],#64 */
  } else {
    /* PASSTHROUGH: the live syscall args (x0..x5) are untouched. */
    ah_emit_w(&p, 0xD2800000u | (nrw << 5) | 8);/* movz x8,#nr */
    ah_emit_w(&p, 0xD4000001u);                 /* svc #0 */
  }

  /* Replay the relocatable post-syscall tail (copied from site + prologue). */
  unsigned char *tail_dst = p;
  for (unsigned long i = 0; i < tail_len; i++) *p++ = tail[i];
  if (stackable_linux_aarch64_relocate_window(
          tail_dst, (uintptr_t)tail, (uintptr_t)tail_dst, tail_len) != 0) {
    return (unsigned char *)0;
  }

  /* Branch back into the target past the patched window. */
  ah_emit_movabs(&p, 16, (uint64_t)(site + patch_len));
  ah_emit_w(&p, 0xD61F0200u);                   /* br x16 */

  /* AArch64 is not I/D coherent — flush the freshly-written stub. */
  __builtin___clear_cache((char *)page, (char *)p);
  return page;
}

/* Entry the driver runs in the tracee. `req_addr` → `struct ah_h1_request`.
 * Returns the number of patched sites. */
long ah_h1_install(unsigned long req_addr) {
  struct ah_h1_request *req = (struct ah_h1_request *)(uintptr_t)req_addr;
  if (req == (void *)0) return -1;
  req->patched_count = 0;
  req->last_diagnostic = 0;

  unsigned int n = req->site_count;
  if (n > AH_H1_MAX_SITES) n = AH_H1_MAX_SITES;

  for (unsigned int idx = 0; idx < n; ++idx) {
    unsigned long site = req->sites[idx].site_addr;
    long nr = req->sites[idx].nr;
    if (site == 0) continue;

    /* Measure the instruction-aligned relocatable tail after the prologue so
     * patch_len >= 16 (the abs-jump width). tail_start = site + 8; need
     * tail_len >= 16 - 8 = 8 (2 A64 instructions). */
    unsigned long tail_start = site + AH_H1_STUB_PROLOGUE;
    struct stackable_linux_trampoline_result meas;
    int rc = stackable_linux_aarch64_measure_original_trampoline(
        (void *)(uintptr_t)tail_start, AH_H1_PATCH_MIN - AH_H1_STUB_PROLOGUE,
        64, &meas);
    if (rc != 0 || meas.copied_len == 0) {
      req->last_diagnostic = meas.diagnostic ? meas.diagnostic : rc;
      continue;
    }
    unsigned long tail_len = meas.copied_len;
    unsigned long patch_len = AH_H1_STUB_PROLOGUE + tail_len;

    unsigned long policy_fn = 0UL;
    int policy_kind = AH_HOOK_LOG;
    if (nr == AH_NR_execve || nr == AH_NR_execveat) {
      policy_fn = (unsigned long)(uintptr_t)&ah_h2_exec_policy;
      policy_kind = AH_HOOK_EXEC;
    }

    unsigned char *hook = ah_h1_emit_stub_hook(
        site, nr, (const unsigned char *)(uintptr_t)tail_start, tail_len,
        patch_len, policy_fn, policy_kind);
    if (hook == (unsigned char *)0) {
      req->last_diagnostic = 12; /* alloc / relocate failed */
      continue;
    }

    struct stackable_linux_patch_result patch;
    rc = stackable_linux_aarch64_patch_absolute_jump_tx(
        (void *)(uintptr_t)site, (void *)hook, 1, &patch);
    if (rc != 0 || patch.patch_live != 1) {
      req->last_diagnostic = patch.diagnostic ? patch.diagnostic : rc;
      continue;
    }
    req->patched_count++;
  }

  return (long)req->patched_count;
}
