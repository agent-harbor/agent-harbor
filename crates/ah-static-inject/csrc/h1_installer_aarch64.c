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
 * backstop, the H5 file/connect/sudo-broker non-exec policies, and the AgentHarborFS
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
 * SBI-A5c-1 — in-tracee NON-EXEC H5 file-interpose policy (aarch64).
 *
 * AArch64 port of ah_h5_file_policy (h1_installer.c). A body-patched
 * file-MUTATING syscall (openat with O_WRONLY/O_CREAT/O_RDWR, mkdirat, unlinkat)
 * whose target path is under an env-configured interpose PREFIX is REDIRECTED to
 * a remote-FS / AgentHarborFS interpose socket (AH_H5_FS_INTERPOSE_SOCKET) over the
 * authoritative agentharborfs-proto SSZ wire (agentharborfs_fs_client_aarch64.c), and the
 * LOCAL syscall is SKIPPED. A path NOT under the prefix passes through to the
 * local FS. write/read/close on a fd we minted at forwarded-openat time forward
 * the byte lifecycle; every other fd fast-passes.
 *
 * The policy returns `struct ah_h5_ctl { long skip; long rc; }` — a 16-byte
 * composite AAPCS64-returned in x0:x1 (skip in x0, rc in x1). The per-site
 * AH_HOOK_H5_NONEXEC hook stub honors that protocol:
 *   skip == 0 → passthrough (re-issue `movz x8,#nr; svc #0`, replay the tail);
 *   skip != 0 → do NOT re-issue; put `rc` in x0 as the synthetic result.
 *
 * Env is read from /proc/self/environ (non-exec syscalls carry no envp), all via
 * raw syscalls so the shim stays zero-DT_NEEDED. renameat/renameat2 under the
 * prefix are passed through (the FsRequest interpose union has no rename verb) —
 * a documented deferral, matching x86_64.
 *
 * connect-redirect (ah_h5_connect_policy, below) is now ALSO ported here — a
 * body-patched connect(2) to a redirect-matched AF_INET destination has its
 * sockaddr_in REWRITTEN IN PLACE (in-process) to a local MITM address per
 * AH_H5_CONNECT_REDIRECT, then the H5 non-exec passthrough re-issues connect to
 * the rewritten address. This reaches x86_64 parity for the in-.text FAST path.
 * ========================================================================== */

#define AH_NR_openat    56
#define AH_NR_unlinkat  35
#define AH_NR_mkdirat   34
#define AH_NR_renameat  38
#define AH_NR_renameat2 276

/* SBI-F1 AgentHarborFS FsRequest client (agentharborfs_fs_client_aarch64.c). Forwards the
 * file lifecycle to a REAL AgentHarborFS interpose daemon over the agentharborfs-proto SSZ
 * wire. `*skip`/`*rc` mirror ah_h5_ctl. */
extern void fsc_openat_forward(const char *sock, const char *path, long flags,
                               long *skip, long *rc);
extern void fsc_write_forward(int fd, const unsigned char *buf, long len,
                              long *skip, long *rc);
extern void fsc_read_forward(int fd, unsigned char *buf, long len,
                             long *skip, long *rc);
extern void fsc_close_forward(int fd, long *skip, long *rc);
extern void fsc_pathop_forward(const char *sock, unsigned char sel,
                               const char *path, long *skip, long *rc);

/* File open flags (Linux asm-generic) that make an openat a WRITE/create. */
#define AH_O_WRONLY 0x1
#define AH_O_RDWR   0x2
#define AH_O_CREAT  0x40

struct ah_h5_ctl {
  long skip; /* 0 = passthrough; non-0 = skip syscall, use `rc` */
  long rc;   /* synthetic x0 when skip != 0 */
};

/* Read /proc/self/environ into an arena buffer and build a NULL-terminated
 * envp-style vector of "KEY=VALUE" pointers (entries are NUL-separated in the
 * file). Returns the vector, or NULL on failure. All raw-syscall. */
static char **ah_read_environ(struct ah_arena *a) {
  const char path[] = "/proc/self/environ";
  long fd = ah_sc3(AH_NR_openat, -100 /*AT_FDCWD*/, (long)(uintptr_t)path, 0);
  if (fd < 0) return (char **)0;
  unsigned long cap = 1 << 15;
  char *buf = (char *)ah_arena_alloc(a, cap + 1);
  if (!buf) { (void)ah_sc1(AH_NR_close, fd); return (char **)0; }
  unsigned long got = 0;
  while (got < cap) {
    long r = ah_sc3(AH_NR_read, fd, (long)(uintptr_t)(buf + got),
                    (long)(cap - got));
    if (r <= 0) break;
    got += (unsigned long)r;
  }
  (void)ah_sc1(AH_NR_close, fd);
  buf[got] = 0;
  unsigned long n = 0;
  for (unsigned long i = 0; i < got; i++) {
    if (buf[i] == 0) n++;
  }
  char **envp = (char **)ah_arena_alloc(a, (n + 2) * sizeof(char *));
  if (!envp) return (char **)0;
  unsigned long k = 0;
  unsigned long start = 0;
  for (unsigned long i = 0; i < got; i++) {
    if (buf[i] == 0) {
      if (i > start) envp[k++] = buf + start;
      start = i + 1;
    }
  }
  if (start < got) envp[k++] = buf + start;
  envp[k] = (char *)0;
  return envp;
}

/* Whether NUL-terminated `s` begins with `prefix`. */
static int ah_starts_with(const char *s, const char *prefix) {
  if (!s || !prefix) return 0;
  unsigned long i = 0;
  while (prefix[i]) {
    if (s[i] != prefix[i]) return 0;
    i++;
  }
  return 1;
}

/* The file-mutating-syscall interposition policy. `nr` is the file syscall
 * number; a1..a5 are the LIVE syscall registers at the site (aarch64):
 *   openat(56):    x0=dirfd x1=pathname x2=flags x3=mode
 *   unlinkat(35):  x0=dirfd x1=pathname x2=flags
 *   mkdirat(34):   x0=dirfd x1=pathname x2=mode
 *   write(64):     x0=fd    x1=buf      x2=len
 *   read(63):      x0=fd    x1=buf      x2=len
 *   close(57):     x0=fd
 * Returns an ah_h5_ctl (x0:x1). */
struct ah_h5_ctl ah_h5_file_policy(long nr, long a1, long a2, long a3, long a4,
                                    long a5);
struct ah_h5_ctl ah_h5_file_policy(long nr, long a1, long a2, long a3, long a4,
                                    long a5) {
  struct ah_h5_ctl pass = {0, 0};
  (void)a4; (void)a5;

  /* --- FAST PATH: write/read/close on a fd we minted at openat time. These
   * carry NO path and MUST stay cheap for the (overwhelmingly common) case of a
   * fd we do NOT own — the fsc_*_forward table lookup fails instantly and
   * returns *skip=0 (passthrough) without reading /proc/self/environ. --- */
  if (nr == AH_NR_write) {
    long skip = 0, rc = 0;
    fsc_write_forward((int)a1, (const unsigned char *)(uintptr_t)a2, a3,
                      &skip, &rc);
    struct ah_h5_ctl ctl = {skip, rc};
    return ctl;
  }
  if (nr == AH_NR_read) {
    long skip = 0, rc = 0;
    fsc_read_forward((int)a1, (unsigned char *)(uintptr_t)a2, a3, &skip, &rc);
    struct ah_h5_ctl ctl = {skip, rc};
    return ctl;
  }
  if (nr == AH_NR_close) {
    long skip = 0, rc = 0;
    fsc_close_forward((int)a1, &skip, &rc);
    struct ah_h5_ctl ctl = {skip, rc};
    return ctl;
  }

  /* --- PATH-BASED ops: openat (byte lifecycle) + mkdirat/unlinkat (metadata). */
  const char *path;
  unsigned char pathop_sel = 0;  /* non-zero → a Mkdir/Unlink metadata op */
  int is_open;

  if (nr == AH_NR_openat) {
    path = (const char *)(uintptr_t)a2;   /* x1 = pathname */
    long flags = a3;                      /* x2 = flags */
    if ((flags & (AH_O_WRONLY | AH_O_RDWR | AH_O_CREAT)) == 0) return pass;
    is_open = 1;
  } else if (nr == AH_NR_mkdirat) {
    path = (const char *)(uintptr_t)a2;   /* x1 = pathname */
    pathop_sel = 0x06;                    /* FsRequest::Mkdir */
    is_open = 0;
  } else if (nr == AH_NR_unlinkat) {
    path = (const char *)(uintptr_t)a2;   /* x1 = pathname */
    pathop_sel = 0x07;                    /* FsRequest::Unlink */
    is_open = 0;
  } else if (nr == AH_NR_renameat || nr == AH_NR_renameat2) {
    return pass;                          /* no rename verb: local FS (deferral) */
  } else {
    return pass;                          /* not a file-mutating nr */
  }
  if (!path) return pass;

  struct ah_arena arena;
  if (!ah_arena_init(&arena, 1 << 17)) return pass; /* 128 KiB scratch */

  char **envp = ah_read_environ(&arena);
  const char *sock = ah_env_lookup(envp, "AH_H5_FS_INTERPOSE_SOCKET");
  const char *prefix = ah_env_lookup(envp, "AH_H5_FS_INTERPOSE_PREFIX");
  if (!sock || !sock[0] || !prefix || !prefix[0]) return pass;

  if (!ah_starts_with(path, prefix)) return pass;

  long skip = 0, rc = 0;
  if (is_open) {
    fsc_openat_forward(sock, path, a3, &skip, &rc);
  } else {
    fsc_pathop_forward(sock, pathop_sel, path, &skip, &rc);
  }
  struct ah_h5_ctl ctl = {skip, rc};
  return ctl;
}

/* Parse "A.B.C.D" into a host-order u32, or return 0 (an invalid/reserved value
 * we treat as no-match) on malformed input. Byte-identical to the x86_64 port. */
static unsigned int ah_parse_ipv4(const char *s, const char *end) {
  unsigned int acc = 0;
  int octet = 0, ndigits = 0, dots = 0, val = 0;
  const char *p = s;
  while (p < end) {
    char c = *p++;
    if (c >= '0' && c <= '9') {
      val = val * 10 + (c - '0');
      ndigits++;
      if (val > 255) return 0;
    } else if (c == '.') {
      if (ndigits == 0) return 0;
      acc = (acc << 8) | (unsigned int)val;
      octet++; dots++; val = 0; ndigits = 0;
      if (dots > 3) return 0;
    } else {
      return 0;
    }
  }
  if (ndigits == 0 || dots != 3) return 0;
  acc = (acc << 8) | (unsigned int)val;
  (void)octet;
  return acc; /* host order; caller converts to BE for sin_addr */
}

/* Parse "IP:PORT" from `s`..`end`; write host-order ip + port. Returns 1 on
 * success, 0 on malformed input. Byte-identical to the x86_64 port. */
static int ah_parse_ip_port(const char *s, const char *end, unsigned int *ip,
                            unsigned int *port) {
  const char *colon = (const char *)0;
  for (const char *p = s; p < end; p++) {
    if (*p == ':') colon = p;
  }
  if (!colon) return 0;
  unsigned int v = ah_parse_ipv4(s, colon);
  if (v == 0) return 0;
  unsigned int pv = 0; int nd = 0;
  for (const char *p = colon + 1; p < end; p++) {
    if (*p < '0' || *p > '9') return 0;
    pv = pv * 10 + (unsigned int)(*p - '0');
    nd++;
    if (pv > 65535) return 0;
  }
  if (nd == 0) return 0;
  *ip = v; *port = pv;
  return 1;
}

/* The connect(2) redirect policy. `nr` is 203 (connect); the args are the LIVE
 * syscall registers: x0=sockfd x1=sockaddr* x2=addrlen. If the destination
 * (AF_INET) matches a configured redirect rule (AH_H5_CONNECT_REDIRECT =
 * "FROMIP:PORT=TOIP:PORT"), the sockaddr is REWRITTEN IN PLACE to the redirect
 * target and the policy returns PASSTHROUGH so the re-issued connect goes to the
 * local MITM address (mirroring the shim's net_redirect). Non-matching / non-AF_
 * INET / no config → passthrough unchanged. Byte-identical logic to x86_64. */
struct ah_h5_ctl ah_h5_connect_policy(long nr, long a1, long a2, long a3);
struct ah_h5_ctl ah_h5_connect_policy(long nr, long a1, long a2, long a3) {
  struct ah_h5_ctl pass = {0, 0};
  (void)nr; (void)a1;
  unsigned char *sa = (unsigned char *)(uintptr_t)a2;
  long addrlen = a3;
  if (!sa || addrlen < 8) return pass;

  /* AF_INET only (family is a u16 at offset 0). sockaddr_in:
   *   u16 sin_family; u16 sin_port(BE); u32 sin_addr(BE). */
  unsigned int fam = (unsigned int)sa[0] | ((unsigned int)sa[1] << 8);
  if (fam != 2 /*AF_INET*/) return pass;
  unsigned int cur_port = ((unsigned int)sa[2] << 8) | (unsigned int)sa[3];
  unsigned int cur_ip =
      ((unsigned int)sa[4] << 24) | ((unsigned int)sa[5] << 16) |
      ((unsigned int)sa[6] << 8) | (unsigned int)sa[7];

  struct ah_arena arena;
  if (!ah_arena_init(&arena, 1 << 17)) return pass; /* 128 KiB (environ + vec) */
  char **envp = ah_read_environ(&arena);
  const char *rules = ah_env_lookup(envp, "AH_H5_CONNECT_REDIRECT");
  if (!rules || !rules[0]) return pass;

  /* rules is a comma-separated list of FROM=TO. Find a FROM matching the
   * current destination and rewrite in place to TO. */
  const char *p = rules;
  while (*p) {
    const char *seg = p;
    while (*p && *p != ',') p++;
    const char *seg_end = p;
    if (*p == ',') p++;
    /* split seg on '=' */
    const char *eq = (const char *)0;
    for (const char *q = seg; q < seg_end; q++) {
      if (*q == '=') { eq = q; break; }
    }
    if (!eq) continue;
    unsigned int fip, fport, tip, tport;
    if (!ah_parse_ip_port(seg, eq, &fip, &fport)) continue;
    if (!ah_parse_ip_port(eq + 1, seg_end, &tip, &tport)) continue;
    if (fip == cur_ip && fport == cur_port) {
      /* Rewrite sin_port + sin_addr in place (both big-endian on the wire). */
      sa[2] = (unsigned char)((tport >> 8) & 0xff);
      sa[3] = (unsigned char)(tport & 0xff);
      sa[4] = (unsigned char)((tip >> 24) & 0xff);
      sa[5] = (unsigned char)((tip >> 16) & 0xff);
      sa[6] = (unsigned char)((tip >> 8) & 0xff);
      sa[7] = (unsigned char)(tip & 0xff);
      break;
    }
  }
  /* Passthrough: the (possibly-rewritten) sockaddr is re-issued by the stub. */
  return pass;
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

/* The classified A64 syscall stub prologue is `movz x8,#nr; … ; svc #0`, where
 * the `svc` sits at a VARIABLE offset from the site (the nr `movz x8`): 4 bytes
 * for musl's adjacent `movz x8,#nr; svc` stub, but 8 bytes for real grok, whose
 * stub interleaves a `mov x29,sp` frame-setup between the nr load and the `svc`
 * (`movz x8,#nr; mov x29,sp; svc #0`). The installer discovers this offset per
 * site (ah_h1_find_svc_off) and reconstructs the ACTUAL prologue in the hook.
 * The 16-byte abs jump overruns into the post-syscall tail. */
/* AArch64 absolute jump patch width (ldr x16,#8; br x16; .quad). */
#define AH_H1_PATCH_MIN 16

/* How far to forward-scan from a site for its controlling `svc #0`. Mirrors the
 * scanner's A64_NR_LOOKBACK backward bound so we recover the SAME `svc` the
 * scanner classified this site by. */
#define AH_H1_SVC_LOOKAHEAD 8

/* A64 classification (local copies of the vendored bodypatch predicates so the
 * installer can vet the pre-`svc` prologue instructions it re-issues). */
static int ah_a64_is_barrier(uint32_t insn) {
  if ((insn & 0xFF000000u) == 0xD4000000u) return 1; /* svc/brk/hlt/…       */
  if ((insn & 0xFE000000u) == 0xD6000000u) return 1; /* br/blr/ret/eret     */
  return 0;
}
static int ah_a64_is_pcrel_addr(uint32_t insn) {
  if ((insn & 0x9F000000u) == 0x90000000u) return 1; /* adrp                */
  if ((insn & 0x9F000000u) == 0x10000000u) return 1; /* adr                 */
  if ((insn & 0x3B000000u) == 0x18000000u) return 1; /* ldr (literal)       */
  return 0;
}

/* Forward-scan from `site` for the `svc #0` that terminates its prologue.
 * Returns the byte offset of the `svc` from `site` (a multiple of 4), or -1 if
 * no `svc` is found within AH_H1_SVC_LOOKAHEAD instructions. */
static long ah_h1_find_svc_off(unsigned long site) {
  for (long k = 0; k < AH_H1_SVC_LOOKAHEAD; k++) {
    uint32_t insn;
    memcpy(&insn, (const void *)(uintptr_t)(site + (unsigned long)k * 4), 4);
    if (insn == 0xD4000001u) return k * 4;
  }
  return -1;
}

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

/* MAP_FIXED_NOREPLACE — place exactly at addr, but fail (EEXIST) instead of
 * clobbering an existing mapping. Lets us probe upward for a free slot. */
#define AH_MAP_FIXED_NOREPLACE 0x100000

/* Place the shared hook pool WITHIN A64 branch range (±128 MB) of the target
 * `.text`. The relocated post-`svc` tail can contain PC-relative branches
 * (grok's execve tail is a `bl` into a nearby function); those are rebased by
 * `relocate_window`, which REFUSES (→ NULL stub → diag 12) if the rebased target
 * no longer fits the imm26/imm19/imm14 field. A default `addr=0` mmap lands in
 * the high mmap arena, hundreds of MB from a low-loaded static binary, so every
 * tail branch would be un-relocatable. We therefore probe UPWARD from a site
 * address (past the target `.text`, which is contiguous) for the first free
 * page-run via MAP_FIXED_NOREPLACE. Falls back to an arbitrary placement only if
 * the probe is exhausted (best-effort). Returns 1 on success, 0 on total mmap
 * failure. */
static int ah_h1_hook_pool_init(unsigned long near) {
  if (ah_h1_hook_pool) return 1;
  ah_h1_hook_pool_cap = (unsigned long)AH_H1_MAX_SITES * 4096UL;
  unsigned long cand = (near + 0xFFFFFUL) & ~0xFFFFFUL; /* 1 MB-align above near */
  for (int i = 0; i < 4096; i++) {
    long m = stackable_linux_aarch64_raw_syscall6(
        AH_NR_mmap, (long)cand, (long)ah_h1_hook_pool_cap,
        PROT_READ | PROT_WRITE | PROT_EXEC,
        MAP_PRIVATE | MAP_ANONYMOUS | AH_MAP_FIXED_NOREPLACE, -1, 0);
    if (m >= 0) {
      /* Success — either at `cand` (FIXED_NOREPLACE honored) or wherever the
       * kernel placed it (old kernel that ignored the flag). Accept it. */
      ah_h1_hook_pool = (unsigned char *)(uintptr_t)m;
      ah_h1_hook_pool_off = 0;
      return 1;
    }
    cand += ah_h1_hook_pool_cap; /* occupied (EEXIST) → step past it */
  }
  long m = stackable_linux_aarch64_raw_syscall6(
      AH_NR_mmap, 0, (long)ah_h1_hook_pool_cap,
      PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (m < 0) return 0;
  ah_h1_hook_pool = (unsigned char *)(uintptr_t)m;
  ah_h1_hook_pool_off = 0;
  return 1;
}

static unsigned char *ah_h1_hook_pool_alloc(void) {
  if (!ah_h1_hook_pool) {
    /* No near-text placement was established — best-effort arbitrary mmap. */
    if (!ah_h1_hook_pool_init(0)) return (unsigned char *)0;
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

/* Emit the passthrough re-issue of the ORIGINAL stub prologue: copy the
 * instructions in [site, site+svc_off) verbatim (relocating any PC-relative
 * BRANCH so it still reaches its absolute target from the hook page), then emit
 * `svc #0`. Unlike the old hardcoded `movz x8,#nr; svc`, this preserves any
 * frame-setup between the nr load and the `svc` (grok's `mov x29,sp`).
 *
 * Returns 0 on success; 1 if a pre-`svc` instruction is non-relocatable (a
 * PC-relative address form — adr/adrp/ldr-literal — or a barrier), so the caller
 * can SAFELY SKIP the site rather than emit a broken stub. */
static int ah_h1_emit_prologue(unsigned char **p, unsigned long site,
                               unsigned long svc_off) {
  const unsigned char *src = (const unsigned char *)(uintptr_t)site;
  for (unsigned long o = 0; o < svc_off; o += 4) {
    uint32_t insn;
    memcpy(&insn, src + o, 4);
    if (ah_a64_is_barrier(insn) || ah_a64_is_pcrel_addr(insn)) return 1;
  }
  unsigned char *dst = *p;
  for (unsigned long o = 0; o < svc_off; o++) dst[o] = src[o];
  *p += svc_off;
  if (stackable_linux_aarch64_relocate_window(
          dst, (uintptr_t)src, (uintptr_t)dst, svc_off) != 0) {
    return 1;
  }
  ah_emit_w(p, 0xD4000001u); /* svc #0 */
  return 0;
}

#define AH_HOOK_LOG        0   /* passthrough (re-issue + tail + branch back) */
#define AH_HOOK_EXEC       1   /* exec route policy (execve/execveat) */
#define AH_HOOK_H5_NONEXEC 2   /* H5 file policy (skip-or-passthrough, x0:x1) */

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
 * H5_NONEXEC (policy_kind == AH_HOOK_H5_NONEXEC) — the file-interpose policy:
 *   stp x29,x30,[sp,#-160]! ; mov x29,sp
 *   stp x0..x15,[sp,#16..#128]      ; save the full caller-saved set (so the
 *                                   ;  SKIP path presents the same register
 *                                   ;  state a real syscall would, sans x0)
 *   mov x5,x4;…;mov x1,x0; movz x0,#nr   ; AAPCS args (nr,a1..a5)
 *   movabs x16,<policy> ; blr x16        ; ah_h5_file_policy → x0=skip x1=rc
 *   str x0,[sp,#144] ; str x1,[sp,#152]  ; stash skip/rc
 *   ldp x0..x15,[sp,#16..#128]           ; restore original syscall registers
 *   ldr x16,[sp,#144] ; cbz x16,PASS     ; skip==0 → passthrough
 *     ldr x0,[sp,#152] ; b DONE          ; skip!=0 → x0 = synthetic rc, no svc
 *   PASS: movz x8,#nr ; svc #0           ; re-issue the original syscall
 *   DONE: ldp x29,x30,[sp],#160
 *   <relocated tail> ; movabs x16,<back> ; br x16
 *
 * On the EXEC route path the policy execve's and never returns; on Local/miss it
 * returns and the passthrough re-issues the original syscall. On H5 the policy
 * returns {skip,rc} in x0:x1 and the stub either re-issues the syscall or
 * synthesizes rc in x0 WITHOUT re-issuing. Returns the hook entry or NULL.
 */
static unsigned char *ah_h1_emit_stub_hook(unsigned long site, long nr,
                                           const unsigned char *tail,
                                           unsigned long tail_len,
                                           unsigned long patch_len,
                                           unsigned long policy_fn,
                                           int policy_kind,
                                           unsigned long svc_off) {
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
    /* PASSTHROUGH: re-issue the ACTUAL prologue (nr load + any frame-setup)
     * then the svc. */
    if (ah_h1_emit_prologue(&p, site, svc_off) != 0) return (unsigned char *)0;
    ah_emit_w(&p, 0xA8C47BFDu);                 /* ldp x29,x30,[sp],#64 */
  } else if (policy_kind == AH_HOOK_H5_NONEXEC) {
    /* --- H5 non-exec policy call (file) — returns {skip,rc} in x0:x1. Save the
     * full caller-saved set x0..x15 so the SKIP path leaves the same register
     * state a real syscall would (kernel preserves x1..x30, sets only x0). --- */
    ah_emit_w(&p, 0xA9B67BFDu);                 /* stp x29,x30,[sp,#-160]! */
    ah_emit_w(&p, 0x910003FDu);                 /* mov x29,sp */
    ah_emit_w(&p, 0xA90107E0u);                 /* stp x0,x1,[sp,#16] */
    ah_emit_w(&p, 0xA9020FE2u);                 /* stp x2,x3,[sp,#32] */
    ah_emit_w(&p, 0xA90317E4u);                 /* stp x4,x5,[sp,#48] */
    ah_emit_w(&p, 0xA9041FE6u);                 /* stp x6,x7,[sp,#64] */
    ah_emit_w(&p, 0xA90527E8u);                 /* stp x8,x9,[sp,#80] */
    ah_emit_w(&p, 0xA9062FEAu);                 /* stp x10,x11,[sp,#96] */
    ah_emit_w(&p, 0xA90737ECu);                 /* stp x12,x13,[sp,#112] */
    ah_emit_w(&p, 0xA9083FEEu);                 /* stp x14,x15,[sp,#128] */
    /* AAPCS args: policy(nr, orig_x0, orig_x1, orig_x2, orig_x3, orig_x4). Each
     * source is consumed before it is overwritten (high→low). */
    ah_emit_w(&p, 0xAA0403E5u);                 /* mov x5,x4 (arg5 = orig x4) */
    ah_emit_w(&p, 0xAA0303E4u);                 /* mov x4,x3 (arg4 = orig x3) */
    ah_emit_w(&p, 0xAA0203E3u);                 /* mov x3,x2 (arg3 = orig x2) */
    ah_emit_w(&p, 0xAA0103E2u);                 /* mov x2,x1 (arg2 = orig x1) */
    ah_emit_w(&p, 0xAA0003E1u);                 /* mov x1,x0 (arg1 = orig x0) */
    ah_emit_w(&p, 0xD2800000u | (nrw << 5) | 0);/* movz x0,#nr (arg0) */
    ah_emit_movabs(&p, 16, (uint64_t)policy_fn);
    ah_emit_w(&p, 0xD63F0200u);                 /* blr x16 */
    ah_emit_w(&p, 0xF90047E0u);                 /* str x0,[sp,#144] (skip) */
    ah_emit_w(&p, 0xF9004BE1u);                 /* str x1,[sp,#152] (rc) */
    ah_emit_w(&p, 0xA94107E0u);                 /* ldp x0,x1,[sp,#16] */
    ah_emit_w(&p, 0xA9420FE2u);                 /* ldp x2,x3,[sp,#32] */
    ah_emit_w(&p, 0xA94317E4u);                 /* ldp x4,x5,[sp,#48] */
    ah_emit_w(&p, 0xA9441FE6u);                 /* ldp x6,x7,[sp,#64] */
    ah_emit_w(&p, 0xA94527E8u);                 /* ldp x8,x9,[sp,#80] */
    ah_emit_w(&p, 0xA9462FEAu);                 /* ldp x10,x11,[sp,#96] */
    ah_emit_w(&p, 0xA94737ECu);                 /* ldp x12,x13,[sp,#112] */
    ah_emit_w(&p, 0xA9483FEEu);                 /* ldp x14,x15,[sp,#128] */
    ah_emit_w(&p, 0xF94047F0u);                 /* ldr x16,[sp,#144] (skip) */
    ah_emit_w(&p, 0xB4000070u);                 /* cbz x16,+12 (→ PASS) */
    ah_emit_w(&p, 0xF9404BE0u);                 /* ldr x0,[sp,#152] (rc→x0) */
    /* b DONE — skip the PASS block. PASS re-issues the ACTUAL prologue
     * (svc_off/4 instrs) + the svc, so DONE is (svc_off/4 + 2) instructions
     * ahead of this branch (the +1 for the svc, +1 for the branch itself). */
    ah_emit_w(&p, 0x14000000u | (uint32_t)((svc_off / 4) + 2)); /* b DONE */
    /* PASS: re-issue the original prologue + svc (passthrough). */
    if (ah_h1_emit_prologue(&p, site, svc_off) != 0) return (unsigned char *)0;
    ah_emit_w(&p, 0xA8CA7BFDu);                 /* DONE: ldp x29,x30,[sp],#160 */
  } else {
    /* PASSTHROUGH: the live syscall args (x0..x5) are untouched; re-issue the
     * ACTUAL prologue (nr load + any frame-setup) then the svc. */
    if (ah_h1_emit_prologue(&p, site, svc_off) != 0) return (unsigned char *)0;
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

  /* Establish the shared hook pool WITHIN A64 branch range of the target
   * `.text` (see ah_h1_hook_pool_init) using the lowest requested site as the
   * anchor to probe upward from. Every relocated tail branch then reaches its
   * in-.text destination. */
  unsigned long min_site = 0;
  for (unsigned int idx = 0; idx < n; ++idx) {
    unsigned long s = req->sites[idx].site_addr;
    if (s != 0 && (min_site == 0 || s < min_site)) min_site = s;
  }
  if (min_site != 0) (void)ah_h1_hook_pool_init(min_site);

  for (unsigned int idx = 0; idx < n; ++idx) {
    unsigned long site = req->sites[idx].site_addr;
    long nr = req->sites[idx].nr;
    if (site == 0) continue;

    /* Locate the controlling `svc #0`. Its byte offset from the site varies:
     * 4 for musl's adjacent `movz x8,#nr; svc`, 8 for grok's
     * `movz x8,#nr; mov x29,sp; svc`. `pre` is the whole prologue length
     * (all instructions up to AND INCLUDING the svc) — the hook reconstructs
     * exactly these, then replays the tail AFTER the svc. */
    long svc_off = ah_h1_find_svc_off(site);
    if (svc_off < 0) {
      req->last_diagnostic = 14; /* not a svc site (scan/reality drift) */
      continue;
    }
    unsigned long pre = (unsigned long)svc_off + 4;

    /* The 16-byte abs jump must fully contain the (non-relocatable) svc so the
     * hook can reconstruct it. If the svc falls beyond the patched window
     * (svc_off + 4 > 16), leave the site UNPATCHED — a safe skip the
     * kernel-boundary backstop covers; a wrong patch is not acceptable. */
    if (pre > AH_H1_PATCH_MIN) continue;

    /* Measure the instruction-aligned relocatable tail AFTER the svc so
     * patch_len reaches >= 16 (the abs-jump width). When the prologue already
     * fills the 16-byte window (pre == 16), no tail is needed. */
    unsigned long tail_start = site + pre;
    unsigned long tail_len = 0;
    if (pre < AH_H1_PATCH_MIN) {
      struct stackable_linux_trampoline_result meas;
      int mrc = stackable_linux_aarch64_measure_original_trampoline(
          (void *)(uintptr_t)tail_start, AH_H1_PATCH_MIN - pre, 64, &meas);
      if (mrc != 0 || meas.copied_len == 0) {
        req->last_diagnostic = meas.diagnostic ? meas.diagnostic : mrc;
        continue;
      }
      tail_len = meas.copied_len;
    }
    unsigned long patch_len = pre + tail_len;

    unsigned long policy_fn = 0UL;
    int policy_kind = AH_HOOK_LOG;
    if (nr == AH_NR_execve || nr == AH_NR_execveat) {
      policy_fn = (unsigned long)(uintptr_t)&ah_h2_exec_policy;
      policy_kind = AH_HOOK_EXEC;
    } else if (nr == AH_NR_openat || nr == AH_NR_unlinkat ||
               nr == AH_NR_mkdirat || nr == AH_NR_renameat ||
               nr == AH_NR_renameat2 || nr == AH_NR_read ||
               nr == AH_NR_write || nr == AH_NR_close) {
      /* SBI-F1: read/write/close route to the SAME H5 file policy — it
       * fast-passes any fd not in the synthetic fd→handle table, and forwards
       * the byte lifecycle (Write/Read/Close over agentharborfs-proto) for the fds it
       * minted at a forwarded openat. */
      policy_fn = (unsigned long)(uintptr_t)&ah_h5_file_policy;
      policy_kind = AH_HOOK_H5_NONEXEC;
    } else if (nr == AH_NR_connect) {
      /* SBI-H5 connect-redirect: the same {skip,rc} non-exec stub. The policy
       * rewrites the sockaddr IN PLACE and returns passthrough, so the stub
       * re-issues connect to the (possibly-rewritten) local MITM address. */
      policy_fn = (unsigned long)(uintptr_t)&ah_h5_connect_policy;
      policy_kind = AH_HOOK_H5_NONEXEC;
    }

    unsigned char *hook = ah_h1_emit_stub_hook(
        site, nr, (const unsigned char *)(uintptr_t)tail_start, tail_len,
        patch_len, policy_fn, policy_kind, (unsigned long)svc_off);
    if (hook == (unsigned char *)0) {
      req->last_diagnostic = 12; /* alloc / relocate / prologue-vet failed */
      continue;
    }

    struct stackable_linux_patch_result patch;
    int rc = stackable_linux_aarch64_patch_absolute_jump_tx(
        (void *)(uintptr_t)site, (void *)hook, 1, &patch);
    if (rc != 0 || patch.patch_live != 1) {
      req->last_diagnostic = patch.diagnostic ? patch.diagnostic : rc;
      continue;
    }
    req->patched_count++;
  }

  return (long)req->patched_count;
}
