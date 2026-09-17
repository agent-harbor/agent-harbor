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

/* ==========================================================================
 * SBI-H2 — in-tracee EXEC route policy (post-detach, raw syscalls only).
 *
 * The H1 hook proved a per-site "log + trampoline-passthrough". H2 replaces the
 * passthrough for the EXEC syscalls (execve nr 59 / execveat nr 322) with a
 * real policy that mirrors the LD_PRELOAD shim's `PassthroughConfig::rewrite`
 * (crates/ah-command-trace-shim/src/passthrough.rs):
 *
 *   1. recover the exec PATHNAME + argv from the still-live syscall registers,
 *   2. render the command string exactly like `render_cmd_string`
 *      (crates/ah-cmdtrace-allowlist) — real program (PATHNAME) + argv[1..],
 *      shell-escaped + space-joined,
 *   3. issue an atomic `AllowlistMatchConsume` RPC to AH_CMDTRACE_ALLOWLIST_SOCKET
 *      (4-byte LE length + a hand-rolled SSZ encoding byte-identical to
 *      ah-command-trace-proto), read the `{route:bool}` response,
 *   4. on route==true, build the Route argv
 *      `["ah","agent","record","--passthrough","--cmd",<cmd>,"--session-socket",
 *        <sess>, (+"--headless"), (+"--parent-recorder-socket",<p>),
 *        "--", <realprog>, argv[1..]]` (program = AH_CMDTRACE_AH_PATH) into a
 *      fresh in-tracee scratch page and re-issue execve with it;
 *      on route==false / any error → passthrough the original exec (fail-safe
 *      Local), exactly like the shim.
 *
 * Env in-tracee: the exec's own `envp` argument (rdx for execve, r10 for
 * execveat) IS the environment about to be installed — we walk that vector for
 * the AH_CMDTRACE_* keys. No /proc/self/environ needed; the values are the ones
 * the exec would carry anyway.
 *
 * Everything here uses raw syscalls only, so it is safe in a libc-less
 * static-pie tracee and keeps the shim zero-DT_NEEDED.
 * ========================================================================== */

/* x86_64 syscall numbers used by the H2 policy (kept explicit so this file is
 * self-contained regardless of the host <sys/syscall.h>). */
#define AH_NR_read     0
#define AH_NR_write    1
#define AH_NR_close    3
#define AH_NR_mmap     9
#define AH_NR_socket   41
#define AH_NR_connect  42
#define AH_NR_setsockopt 54
#define AH_NR_execve   59
#define AH_NR_execveat 322

#define AH_AF_UNIX      1
#define AH_SOCK_STREAM  1
#define AH_SOL_SOCKET   1
#define AH_SO_RCVTIMEO  20
#define AH_SO_SNDTIMEO  21

static long ah_sc1(long nr, long a) {
  return stackable_linux_raw_syscall6(nr, a, 0, 0, 0, 0, 0);
}
static long ah_sc3(long nr, long a, long b, long c) {
  return stackable_linux_raw_syscall6(nr, a, b, c, 0, 0, 0);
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

/* A tiny bump arena over an anonymous mmap page-run. The policy allocates all
 * of its scratch (the rendered command, the SSZ payload, the Route argv/pointer
 * arrays) out of one arena so there is no libc malloc. */
struct ah_arena {
  unsigned char *base;
  unsigned long  off;
  unsigned long  cap;
};

static int ah_arena_init(struct ah_arena *a, unsigned long cap) {
  /* round up to a page */
  cap = (cap + 4095UL) & ~4095UL;
  long m = stackable_linux_raw_syscall6(AH_NR_mmap, 0, (long)cap,
                                        PROT_READ | PROT_WRITE,
                                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (m < 0) return 0;
  a->base = (unsigned char *)(uintptr_t)m;
  a->off = 0;
  a->cap = cap;
  return 1;
}

static void *ah_arena_alloc(struct ah_arena *a, unsigned long n) {
  /* 8-byte align */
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

/* Append one shell-escaped argument to `out`/`*len` (bounded by `cap`),
 * mirroring shell_escape_bytes: empty -> '' ; all-safe -> bare ;
 * else single-quoted with ' rendered as '\'' . Returns 0 on overflow. */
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

/* Render the command string (into an arena buffer) exactly like
 * render_cmd_string over [program, argv[1], argv[2], ...]. `program` is the
 * exec PATHNAME (the real target); `argv` is the caller's argv. Returns a
 * NUL-terminated string and writes its byte length (excluding NUL) to *out_len,
 * or NULL on failure. */
static char *ah_render_cmd(struct ah_arena *a, const char *program,
                           char *const *argv, unsigned long *out_len) {
  unsigned long argc = ah_veclen(argv);
  /* Worst-case size: every byte escaped to 4 + quotes + spaces. */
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

/* Build an AF_UNIX sockaddr for `path` into `sa` (108-byte sun_path). Returns
 * the sockaddr length, or 0 if the path does not fit. Layout: u16 family + path. */
static unsigned long ah_build_sockaddr_un(unsigned char *sa, const char *path) {
  unsigned long plen = ah_strlen(path);
  if (plen >= 108) return 0;
  sa[0] = AH_AF_UNIX & 0xff;
  sa[1] = (AH_AF_UNIX >> 8) & 0xff;
  for (unsigned long i = 0; i < plen; i++) sa[2 + i] = (unsigned char)path[i];
  sa[2 + plen] = 0;
  return 2 + plen + 1;
}

/* Issue the AllowlistMatchConsume RPC. `cmd`/`cmd_len` is the rendered command.
 * Returns 1 = route (rewrite to Route), 0 = local (any error / miss).
 *
 * Wire format (cross-checked against ah-command-trace-proto's SSZ encoding):
 *   Request  = 4-byte LE total-length prefix
 *              || 0x06 (union selector, variant index 6 = AllowlistMatchConsume)
 *              || u32 LE offset = 4 (the single Vec<u8> field's SSZ offset)
 *              || <command bytes>
 *   Response = 4-byte LE length prefix (== 2)
 *              || 0x02 (union selector, variant index 2)
 *              || route:u8 (0/1)
 */
static int ah_allowlist_route(struct ah_arena *a, const char *sock_path,
                              const char *cmd, unsigned long cmd_len) {
  if (!sock_path || !sock_path[0]) return 0; /* fail-safe Local */

  long fd = stackable_linux_raw_syscall6(AH_NR_socket, AH_AF_UNIX,
                                         AH_SOCK_STREAM, 0, 0, 0, 0);
  if (fd < 0) return 0;

  int route = 0;

  /* Bounded round-trip: 500ms send/recv timeout (struct timeval{sec,usec}). */
  long tv[2]; tv[0] = 0; tv[1] = 500000;
  (void)stackable_linux_raw_syscall6(AH_NR_setsockopt, fd, AH_SOL_SOCKET,
                                     AH_SO_RCVTIMEO, (long)(uintptr_t)tv,
                                     (long)sizeof(tv), 0);
  (void)stackable_linux_raw_syscall6(AH_NR_setsockopt, fd, AH_SOL_SOCKET,
                                     AH_SO_SNDTIMEO, (long)(uintptr_t)tv,
                                     (long)sizeof(tv), 0);

  unsigned char *sa = (unsigned char *)ah_arena_alloc(a, 128);
  if (!sa) goto done;
  unsigned long sa_len = ah_build_sockaddr_un(sa, sock_path);
  if (sa_len == 0) goto done;
  if (stackable_linux_raw_syscall6(AH_NR_connect, fd, (long)(uintptr_t)sa,
                                   (long)sa_len, 0, 0, 0) < 0)
    goto done;

  /* Build the SSZ request body: 0x06 || u32 LE 4 || command. */
  unsigned long body_len = 1 + 4 + cmd_len;
  unsigned char *msg = (unsigned char *)ah_arena_alloc(a, 4 + body_len);
  if (!msg) goto done;
  /* 4-byte LE frame length = body_len */
  msg[0] = (unsigned char)(body_len & 0xff);
  msg[1] = (unsigned char)((body_len >> 8) & 0xff);
  msg[2] = (unsigned char)((body_len >> 16) & 0xff);
  msg[3] = (unsigned char)((body_len >> 24) & 0xff);
  msg[4] = 0x06;              /* union selector: AllowlistMatchConsume */
  msg[5] = 0x04; msg[6] = 0x00; msg[7] = 0x00; msg[8] = 0x00; /* offset=4 */
  for (unsigned long i = 0; i < cmd_len; i++) msg[9 + i] = (unsigned char)cmd[i];

  /* write-all */
  {
    unsigned long total = 4 + body_len, sent = 0;
    while (sent < total) {
      long w = ah_sc3(AH_NR_write, fd, (long)(uintptr_t)(msg + sent),
                      (long)(total - sent));
      if (w <= 0) goto done;
      sent += (unsigned long)w;
    }
  }

  /* Read the 4-byte response length, then the body. */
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
    /* Response union selector 0x02 (AllowlistMatchConsume) + route:u8. */
    if (rbuf[0] == 0x02 && rbuf[1] != 0) route = 1;
  }

done:
  (void)ah_sc1(AH_NR_close, fd);
  return route;
}

/* Build the Route argv/envp in the arena and re-issue execve with it. On any
 * allocation failure this returns (the caller then passes through). On success
 * it does not return (the process image is replaced). */
static void ah_exec_route(struct ah_arena *a, const char *ah_path,
                          const char *sess, const char *headless,
                          const char *parent, const char *cmd,
                          const char *program, char *const *argv,
                          char *const *envp) {
  unsigned long argc = ah_veclen(argv);

  /* Count Route argv slots:
   *   ah, agent, record, --passthrough, --cmd, <cmd>, --session-socket, <sess>
   *   (+ --headless)
   *   (+ --parent-recorder-socket, <parent>)
   *   --, <program>, argv[1..]  */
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

  /* Re-issue execve(ah_path, nargv, envp). Keep the exec's own env (the
   * recursion guard AH_CMDTRACE_SKIP_REWRITE is not needed post-detach: the
   * Route program is `ah`, not a re-scanned static target). */
  (void)stackable_linux_raw_syscall6(AH_NR_execve, (long)(uintptr_t)ah_path,
                                     (long)(uintptr_t)nargv,
                                     (long)(uintptr_t)envp, 0, 0, 0);
  /* execve only returns on failure — fall back to passthrough (caller). */
}

/* ==========================================================================
 * SBI-H5 — sudo/elevation exec interposition (folded into the H2 exec policy).
 *
 * Mirrors the LD_PRELOAD shim's SudoInterceptConfig::rewrite
 * (crates/ah-command-trace-shim/src/passthrough.rs): an exec of an elevation
 * binary (basename `sudo`, at any absolute path) is REWRITTEN to the broker
 * client form `<broker-client> client <argv[1..]>` with a skip guard env so the
 * broker (and the real sudo it eventually execs) is not re-intercepted.
 *
 * Interception is active when BOTH:
 *   - AH_SUDO_INTERCEPT is truthy, AND
 *   - AH_SUDO_SOCKET is set (broker armed), AND
 *   - AH_SUDO_BROKER_CLIENT resolves the client binary,
 * and the skip guard AH_SUDO_INTERCEPT_SKIP is NOT already set.
 * ========================================================================== */

/* Basename of `path` (past the last '/'); `path` itself if it has no '/'. */
static const char *ah_basename(const char *path) {
  const char *b = path;
  for (const char *p = path; *p; p++) {
    if (*p == '/') b = p + 1;
  }
  return b;
}

/* Whether `argv0` names a known elevation binary (basename `sudo`), matching
 * is_elevation_binary in the shim: an absolute /usr/bin/sudo or a bare `sudo`. */
static int ah_is_elevation_binary(const char *argv0) {
  if (!argv0) return 0;
  const char *b = ah_basename(argv0);
  return b[0] == 's' && b[1] == 'u' && b[2] == 'd' && b[3] == 'o' && b[4] == 0;
}

/* Whether env value `v` is truthy (present + not "0"/"false"), mirroring the
 * shim's is_truthy for the sudo-intercept gate. */
static int ah_is_truthy(const char *v) {
  if (!v || !v[0]) return 0;
  if (v[0] == '0' && v[1] == 0) return 0;
  if ((v[0] == 'f' || v[0] == 'F') && (v[1] == 'a' || v[1] == 'A') &&
      (v[2] == 'l' || v[2] == 'L') && (v[3] == 's' || v[3] == 'S') &&
      (v[4] == 'e' || v[4] == 'E') && v[5] == 0)
    return 0;
  return 1;
}

/* Build the sudo-broker argv/envp in the arena and re-issue execve with it,
 * mirroring SudoInterceptConfig::rewrite:
 *   argv = [<broker-client>, "client", argv[1], argv[2], ...]
 *   envp = <original env with any AH_SUDO_INTERCEPT_SKIP dropped> +
 *          "AH_SUDO_INTERCEPT_SKIP=1"
 * On success it does not return (image replaced); on any alloc failure it
 * returns so the caller passes the original exec through. */
static void ah_exec_sudo_broker(struct ah_arena *a, const char *broker_client,
                                char *const *argv, char *const *envp) {
  unsigned long argc = ah_veclen(argv);
  /* Route argv: broker_client, "client", argv[1..] , NULL. */
  unsigned long slots = 2 + (argc > 1 ? argc - 1 : 0);
  char **nargv = (char **)ah_arena_alloc(a, (slots + 1) * sizeof(char *));
  if (!nargv) return;
  unsigned long k = 0;
  nargv[k++] = (char *)broker_client;
  nargv[k++] = (char *)"client";
  for (unsigned long i = 1; i < argc; i++) nargv[k++] = argv[i];
  nargv[k] = (char *)0;

  /* Copy envp dropping any pre-existing skip var, then append the skip guard. */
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

  (void)stackable_linux_raw_syscall6(
      AH_NR_execve, (long)(uintptr_t)broker_client, (long)(uintptr_t)nargv,
      (long)(uintptr_t)nenvp, 0, 0, 0);
  /* execve only returns on failure — fall back to passthrough (caller). */
}

/* The in-tracee EXEC policy entry called from the per-site hook stub for
 * execve/execveat. `nr` is the exec syscall number (59 or 322). The remaining
 * args are the LIVE syscall registers at the site:
 *   execve   (59):  rdi=pathname rsi=argv rdx=envp
 *   execveat (322): rdi=dirfd rsi=pathname rdx=argv r10=envp
 * On route==true this re-issues execve with the Route argv and never returns;
 * otherwise (miss / any error) it returns so the stub passes through the
 * original exec. */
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

  /* SBI-H5 sudo interposition FIRST: an elevation exec is routed to the broker
   * client (not the allowlist/record path). Gated exactly like the shim. */
  if (ah_is_elevation_binary(program) &&
      !ah_is_truthy(ah_env_lookup(envp, "AH_SUDO_INTERCEPT_SKIP")) &&
      ah_is_truthy(ah_env_lookup(envp, "AH_SUDO_INTERCEPT"))) {
    const char *sudo_sock = ah_env_lookup(envp, "AH_SUDO_SOCKET");
    const char *broker    = ah_env_lookup(envp, "AH_SUDO_BROKER_CLIENT");
    if (sudo_sock && sudo_sock[0] && broker && broker[0]) {
      ah_exec_sudo_broker(&arena, broker, argv, envp);
      /* Broker re-issue failed — passthrough the original sudo. */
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

  /* Allowlist gate — fail-safe Local on absence/error, exactly like the shim.
   * A missing session socket also forces Local (the Route needs it). */
  if (!ah_allowlist_route(&arena, sock, cmd, cmd_len)) return 0;
  if (!sess || !sess[0]) return 0;

  ah_exec_route(&arena, ahb, sess, hdl, par, cmd, program, argv, envp);
  /* Route re-issue failed (or was skipped) — passthrough. */
  return 0;
}

/* ==========================================================================
 * SBI-H5 — in-tracee NON-EXEC interposition (file-mutating syscalls + connect).
 *
 * H2 proved the exec route policy at a body-patched exec site. H5 extends the
 * SAME per-site mechanism (the patch IS the interception) to NON-exec syscalls,
 * giving the in-process file / connect parity the exec-only supervisor lacks:
 *
 *   - ah_h5_file_policy: a body-patched file-write syscall (openat with
 *     O_WRONLY/O_CREAT/O_RDWR, unlinkat, renameat/renameat2, mkdirat) whose
 *     target path is under an env-configured interpose PREFIX is REDIRECTED —
 *     the op is forwarded to a remote-FS / AgentHarborFS interpose socket
 *     (AH_H5_FS_INTERPOSE_SOCKET), mirroring how the agentharborfs-interpose-shim
 *     forwards an FsRequest, and the LOCAL syscall is SKIPPED (a synthetic
 *     success rc is returned). A path NOT under the prefix passes through to the
 *     local FS unchanged.
 *
 *   - ah_h5_connect_policy: a body-patched connect(2) to a redirect-matched
 *     destination has its sockaddr REWRITTEN IN PLACE to a local MITM address
 *     (AH_H5_CONNECT_REDIRECT = "FROMIP:PORT=TOIP:PORT"), mirroring the shim's
 *     net_redirect; the passthrough then re-issues connect to the new address.
 *
 * Missed-site backstop (SBI-F2, formerly the multithreaded-backstop limitation):
 * non-exec interposition here is the PRIMARY route — the patch catches the site
 * in-process. A MISSED non-exec site (a `0f 05` the scan didn't patch) is no
 * longer silently RET_ALLOW'd: in production `want_notif` mode the seccomp
 * filter routes the H5 non-exec set (openat/write/close/connect) to
 * SECCOMP_RET_USER_NOTIF, so the EXTERNAL notifier (a separate process — no
 * in-process SIGSYS handler, hence no crash on a multithreaded runtime like
 * grok, the H4c finding) applies this SAME policy at the kernel boundary via a
 * brief PTRACE_SEIZE (see crates/ah-static-inject/src/notifier.rs). openat path
 * redirect is applied from the notifier; write/close/connect redirect from the
 * notifier is a documented deferral (observe+record + CONTINUE) — the patched
 * site remains the full-fidelity route for those.
 *
 * Env is read from /proc/self/environ (non-exec syscalls carry no envp), all
 * via raw syscalls so the shim stays zero-DT_NEEDED.
 *
 * The policy return convention (SysV rax:rdx pair) lets the hook stub choose
 * between PASSTHROUGH and SKIP-with-synthetic-rc:
 *   struct ah_h5_ctl { long skip; long rc; }
 *     skip == 0 → passthrough (re-issue the original syscall);
 *     skip != 0 → do NOT re-issue; place `rc` in rax as the syscall result.
 * ========================================================================== */

#define AH_NR_openat   257
#define AH_NR_unlinkat 263
#define AH_NR_renameat 264
#define AH_NR_mkdirat  258
#define AH_NR_renameat2 316

/* SBI-F1 AgentHarborFS FsRequest client (agentharborfs_fs_client.c). These forward the file
 * lifecycle (openat with write intent → Create/Open; write → Write; close →
 * Close; read → Read best-effort) to a REAL AgentHarborFS interpose daemon over the
 * authoritative agentharborfs-proto SSZ wire, so file BYTES land in the overlay by
 * handle. `*skip`/`*rc` mirror ah_h5_ctl: skip!=0 → do not re-issue the local
 * syscall, use `rc` as the result. */
extern void fsc_openat_forward(const char *sock, const char *path, long flags,
                               long *skip, long *rc);
extern void fsc_write_forward(int fd, const unsigned char *buf, long len,
                              long *skip, long *rc);
extern void fsc_read_forward(int fd, unsigned char *buf, long len,
                             long *skip, long *rc);
extern void fsc_close_forward(int fd, long *skip, long *rc);
extern void fsc_pathop_forward(const char *sock, unsigned char sel,
                               const char *path, long *skip, long *rc);

/* File open flags (x86_64/Linux) that make an openat a WRITE/create. */
#define AH_O_WRONLY 0x1
#define AH_O_RDWR   0x2
#define AH_O_CREAT  0x40

struct ah_h5_ctl {
  long skip; /* 0 = passthrough; non-0 = skip syscall, use `rc` */
  long rc;   /* synthetic rax when skip != 0 */
};

/* Read /proc/self/environ into an arena buffer and build a NULL-terminated
 * envp-style vector of "KEY=VALUE" pointers (entries are NUL-separated in the
 * file). Returns the vector, or NULL on failure. All raw-syscall. */
static char **ah_read_environ(struct ah_arena *a) {
  const char path[] = "/proc/self/environ";
  long fd = ah_sc3(AH_NR_openat, -100 /*AT_FDCWD*/, (long)(uintptr_t)path, 0);
  if (fd < 0) return (char **)0;
  /* Read up to 32 KiB of environ (leaves arena headroom for the envp vector +
   * the policy's later sockaddr/message scratch). */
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
  /* Count entries (NUL-separated). */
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
 * number; the remaining args are the LIVE syscall registers at the site.
 * Argument layout (x86_64):
 *   openat(257):    rdi=dirfd rsi=pathname rdx=flags r10=mode
 *   unlinkat(263):  rdi=dirfd rsi=pathname rdx=flags
 *   mkdirat(258):   rdi=dirfd rsi=pathname rdx=mode
 *   renameat(264):  rdi=olddirfd rsi=oldpath rdx=newdirfd r10=newpath
 *   renameat2(316): rdi=olddirfd rsi=oldpath rdx=newdirfd r10=newpath r8=flags
 *
 * Returns an ah_h5_ctl (rax:rdx). If the primary path is under the configured
 * interpose PREFIX and the op is a MUTATION, the op is forwarded to the
 * interpose socket and the LOCAL syscall is SKIPPED (rc=0 success for
 * openat/mkdirat/unlinkat/renameat). Otherwise skip=0 (passthrough to local
 * FS). Fail-safe: any error / no config → passthrough. */
struct ah_h5_ctl ah_h5_file_policy(long nr, long a1, long a2, long a3, long a4,
                                    long a5);
struct ah_h5_ctl ah_h5_file_policy(long nr, long a1, long a2, long a3, long a4,
                                    long a5) {
  struct ah_h5_ctl pass = {0, 0};
  (void)a4; (void)a5;

  /* --- FAST PATH: write/read/close on a fd we minted at openat time. These
   * carry NO path and MUST stay cheap for the (overwhelmingly common) case of a
   * fd we do NOT own — the fsc_*_forward table lookup fails instantly and
   * returns *skip=0 (passthrough) without reading /proc/self/environ or opening
   * a socket. Only a fd in our synthetic table is forwarded to the daemon. --- */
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

  /* --- PATH-BASED ops: openat (byte lifecycle) + mkdirat/unlinkat (metadata).
   * These need the interpose socket + prefix from the environ. --- */
  const char *path;
  unsigned char pathop_sel = 0;  /* non-zero → a Mkdir/Unlink metadata op */
  int is_open;

  if (nr == AH_NR_openat) {
    path = (const char *)(uintptr_t)a2;   /* rsi = pathname */
    long flags = a3;                      /* rdx = flags */
    /* Only WRITE-intent opens are forwarded (a read-only open of a workspace
     * file must still resolve locally so unrelated reads are unaffected). */
    if ((flags & (AH_O_WRONLY | AH_O_RDWR | AH_O_CREAT)) == 0) return pass;
    is_open = 1;
  } else if (nr == AH_NR_mkdirat) {
    path = (const char *)(uintptr_t)a2;   /* rsi = pathname */
    pathop_sel = 0x06;                    /* FsRequest::Mkdir */
    is_open = 0;
  } else if (nr == AH_NR_unlinkat) {
    path = (const char *)(uintptr_t)a2;   /* rsi = pathname */
    pathop_sel = 0x07;                    /* FsRequest::Unlink */
    is_open = 0;
  } else if (nr == AH_NR_renameat || nr == AH_NR_renameat2) {
    /* No FsRequest rename verb exists in agentharborfs-proto; a prefix-scoped rename
     * is passed through to the local FS (documented deferral). */
    return pass;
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

  /* Only redirect paths under the interpose prefix; others land locally. */
  if (!ah_starts_with(path, prefix)) return pass;

  long skip = 0, rc = 0;
  if (is_open) {
    /* Forward the open to the REAL AgentHarborFS daemon (Create/Open over the
     * agentharborfs-proto SSZ wire), record the fd→handle mapping, and return the
     * synthetic fd so the agent's subsequent write(fd)/close(fd) name it. */
    fsc_openat_forward(sock, path, a3, &skip, &rc);
  } else {
    fsc_pathop_forward(sock, pathop_sel, path, &skip, &rc);
  }
  struct ah_h5_ctl ctl = {skip, rc};
  return ctl;
}

/* Parse "A.B.C.D" into a big-endian u32 (network order in sin_addr), or return
 * 0 (an invalid/reserved value we treat as no-match) on malformed input. */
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
 * success, 0 on malformed input. */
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

/* The connect(2) redirect policy. `nr` is 42 (connect); the args are the LIVE
 * syscall registers: rdi=sockfd rsi=sockaddr* rdx=addrlen. If the destination
 * (AF_INET) matches a configured redirect rule (AH_H5_CONNECT_REDIRECT =
 * "FROMIP:PORT=TOIP:PORT"), the sockaddr is REWRITTEN IN PLACE to the redirect
 * target and the policy returns PASSTHROUGH so the re-issued connect goes to the
 * local MITM address (mirroring the shim's net_redirect). Non-matching / non-AF_
 * INET / no config → passthrough unchanged. */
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

/* SBI-H4c: rebase relative control-flow (`call`/`jmp`/`jcc`) copied out of the
 * target's post-syscall tail into the emitted hook page. On real grok the exec
 * stub is `mov eax,59; syscall; mov rdi,rax; call __syscall_ret`, so the tail
 * replayed by the passthrough path contains a `call rel32` whose displacement
 * must point from the HOOK PAGE to musl's `__syscall_ret`. Defined in the
 * vendored bodypatch.c. Returns 0 on success, non-0 (diag 11) if a displacement
 * cannot be re-encoded. */
extern int stackable_linux_relocate_window(unsigned char *tramp,
                                           unsigned long orig_addr,
                                           unsigned long tramp_addr,
                                           unsigned long copied);

/* Prologue of a classified syscall stub: `b8 <imm32>` (mov eax,nr, 5 bytes) +
 * `0f 05` (syscall, 2 bytes). */
#define AH_H1_STUB_PROLOGUE 7

/*
 * Per-site hook stub, emitted at run time into an RX page.
 *
 * Two shapes, selected by `policy_fn`:
 *
 * NON-EXEC (policy_fn == 0) — the H1 log + trampoline-passthrough:
 *   push rax..r11 (all args + scratch)
 *   mov eax,1 ; mov edi,2 ; movabs rsi,<msg> ; mov edx,<len> ; syscall   ; write(2)
 *   pop r11..rax
 *   mov eax,<nr> ; syscall                         ; re-issue original
 *   <tail bytes copied from site+7 .. site+7+tail_len>
 *   movabs rax,<site + patch_len> ; jmp rax        ; back into the target
 *
 * EXEC (policy_fn = &ah_h2_exec_policy) — the H2 route policy:
 *   push rax..r11 (preserve the live syscall registers)
 *   ; call ah_h2_exec_policy(nr, rdi, rsi, rdx, r10) under a 16-aligned frame.
 *   ; SysV call args: rdi=nr, rsi=orig_rdi, rdx=orig_rsi, rcx=orig_rdx, r8=orig_r10
 *   push rbp ; mov rbp,rsp ; and rsp,-16
 *   mov rsi,rdi ; mov rdx,orig_rsi ; mov rcx,orig_rdx ; mov r8,orig_r10 ; mov edi,nr
 *   movabs rax,<policy> ; call rax
 *   mov rsp,rbp ; pop rbp
 *   pop r11..rax                                   ; restore original exec args
 *   mov eax,<nr> ; syscall                         ; PASSTHROUGH (policy said Local
 *                                                  ;  or errored — on Route the
 *                                                  ;  policy execve'd and never
 *                                                  ;  returned here)
 *   <tail bytes> ; movabs rax,<back> ; jmp rax
 *
 * The message bytes live near the end of the same page. Returns the hook entry
 * or NULL.
 */
/* Shared hook-page pool.
 *
 * SBI-H3's seccomp backstop needs a SINGLE contiguous PC range to allowlist for
 * the emitted per-site hook stubs (a patched site re-issues its ORIGINAL
 * syscall from inside its emitted hook page; that `syscall` PC must be
 * allowlisted or it would trap the backstop). Rather than one independent mmap
 * per site (non-contiguous, un-allowlistable as a range), all hook stubs are
 * carved from ONE up-front RWX region so their PCs form a single [start,end)
 * that `ah_h1_hook_pool_start/end` export for the backstop's PC-range filter.
 *
 * Sized for AH_H1_MAX_SITES stubs at up to 4 KiB each. The pool is mapped RWX
 * (not flipped to RX) because stubs are written then executed and we keep it
 * simple; the page range is still a tight allowlist for the backstop. */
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

/* Carve one page-aligned 4 KiB slot from the pool (lazily mapped). */
static unsigned char *ah_h1_hook_pool_alloc(void) {
  if (!ah_h1_hook_pool) {
    ah_h1_hook_pool_cap = (unsigned long)AH_H1_MAX_SITES * 4096UL;
    long mapped = stackable_linux_raw_syscall6(
        SYS_mmap, 0, (long)ah_h1_hook_pool_cap,
        PROT_READ | PROT_WRITE | PROT_EXEC,
        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mapped < 0) return (unsigned char *)0;
    ah_h1_hook_pool = (unsigned char *)(uintptr_t)mapped;
    ah_h1_hook_pool_off = 0;
  }
  if (ah_h1_hook_pool_off + 4096 > ah_h1_hook_pool_cap) return (unsigned char *)0;
  unsigned char *slot = ah_h1_hook_pool + ah_h1_hook_pool_off;
  ah_h1_hook_pool_off += 4096;
  return slot;
}

/* Hook policy kind selecting the stub shape emitted at a patched site. */
#define AH_HOOK_LOG        0  /* H1 log + trampoline-passthrough (default). */
#define AH_HOOK_EXEC       1  /* H2/H5 exec route policy (execve/execveat). */
#define AH_HOOK_H5_NONEXEC 2  /* H5 file/connect policy (skip-or-passthrough). */

static unsigned char *ah_h1_emit_stub_hook(unsigned long site,
                                           long nr,
                                           const unsigned char *tail,
                                           unsigned long tail_len,
                                           unsigned long patch_len,
                                           unsigned long policy_fn,
                                           int policy_kind) {
  unsigned char *page = ah_h1_hook_pool_alloc();
  if (page == (unsigned char *)0) return (unsigned char *)0;

  char *msg = (char *)(page + 4096 - 64);
  long msglen = ah_h1_fmt_nr(msg, nr);

  unsigned char *p = page;

  /* Preserve r14/r15 first: the H5 non-exec branch uses them as scratch to
   * carry the policy's (skip, rc) result across the register-restore `pop`s.
   * They are restored just before the jump back into the target so the target's
   * r14/r15 are untouched. (The LOG/EXEC branches leave them unused but the
   * matched push/pop keeps the stub uniform + stack-balanced.) */
  *p++ = 0x41; *p++ = 0x56;             /* push r14 */
  *p++ = 0x41; *p++ = 0x57;             /* push r15 */

  /* push rax,rdi,rsi,rdx,r10,r8,r9,rcx,r11  (preserve syscall registers so the
   * PASSTHROUGH `pop`s below restore the ORIGINAL exec args after the policy
   * returns). The exec branch reads the live arg registers directly (they are
   * unmodified by the pushes), so no stack-slot indexing is needed. */
  *p++ = 0x50;                          /* push rax */
  *p++ = 0x57;                          /* push rdi */
  *p++ = 0x56;                          /* push rsi */
  *p++ = 0x52;                          /* push rdx */
  *p++ = 0x41; *p++ = 0x52;             /* push r10 */
  *p++ = 0x41; *p++ = 0x50;             /* push r8  */
  *p++ = 0x41; *p++ = 0x51;             /* push r9  */
  *p++ = 0x51;                          /* push rcx */
  *p++ = 0x41; *p++ = 0x53;             /* push r11 */

  if (policy_kind == AH_HOOK_EXEC) {
    /* --- EXEC route policy call --- */
    /* Establish a 16-byte-aligned frame: push rbp; mov rbp,rsp; and rsp,-16. */
    *p++ = 0x55;                        /* push rbp */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xe5;   /* mov rbp,rsp */
    *p++ = 0x48; *p++ = 0x83; *p++ = 0xe4; *p++ = 0xf0; /* and rsp,-16 */

    /* Load the SysV call args from the still-live registers:
     *   rdi (arg0) = nr            (immediate)
     *   rsi (arg1) = orig rdi      (current rdi = exec pathname/dirfd)
     *   rdx (arg2) = orig rsi      (current rsi = argv/pathname)
     *   rcx (arg3) = orig rdx      (current rdx = envp/argv)
     *   r8  (arg4) = orig r10      (current r10 = envp for execveat)
     *
     * r8 = orig r10 first (r10 is otherwise untouched by the shuffle), then
     * rcx = orig rdx, then rdx = orig rsi, then rsi = orig rdi (each source is
     * consumed before it is overwritten). */
    *p++ = 0x4d; *p++ = 0x89; *p++ = 0xd0;   /* mov r8,r10  (arg4 = orig r10) */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xd1;   /* mov rcx,rdx (arg3 = orig rdx) */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xf2;   /* mov rdx,rsi (arg2 = orig rsi) */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xfe;   /* mov rsi,rdi (arg1 = orig rdi) */
    *p++ = 0xbf;                              /* mov edi,<nr> (arg0) */
    { uint32_t n = (uint32_t)nr; memcpy(p, &n, 4); p += 4; }

    /* movabs rax,<policy>; call rax */
    *p++ = 0x48; *p++ = 0xb8;
    { uint64_t f = (uint64_t)policy_fn; memcpy(p, &f, 8); p += 8; }
    *p++ = 0xff; *p++ = 0xd0;                 /* call rax */

    /* Tear down the aligned frame. */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xec;   /* mov rsp,rbp */
    *p++ = 0x5d;                              /* pop rbp */
    /* EXEC policy either execve'd (never returns) or wants passthrough — leave
     * r14/r15 at their (preserved) values so the tail restores them cleanly. */
    *p++ = 0x4d; *p++ = 0x31; *p++ = 0xf6;   /* xor r14,r14 (skip=0 → passthru)*/
  } else if (policy_kind == AH_HOOK_H5_NONEXEC) {
    /* --- H5 non-exec policy call (file/connect) — returns (skip,rc) in
     * rax:rdx. Same aligned-frame + arg-shuffle as EXEC, but the policy takes up
     * to SIX args (renameat2 needs the r8 flags):
     *   rdi(arg0)=nr rsi(arg1)=orig_rdi rdx(arg2)=orig_rsi rcx(arg3)=orig_rdx
     *   r8(arg4)=orig_r10 r9(arg5)=orig_r8
     * Shuffle so each source is consumed before being overwritten:
     *   r9 = orig r8; r8 = orig r10; rcx = orig rdx; rdx = orig rsi;
     *   rsi = orig rdi; edi = nr. The live arg registers are still the ORIGINALS
     * here (nothing above this branch clobbered them), so the shuffle reads them
     * directly — the H1 log is emitted AFTER the policy call, once the args have
     * been copied into the call registers. */
    *p++ = 0x55;                        /* push rbp */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xe5;   /* mov rbp,rsp */
    *p++ = 0x48; *p++ = 0x83; *p++ = 0xe4; *p++ = 0xf0; /* and rsp,-16 */

    *p++ = 0x4d; *p++ = 0x89; *p++ = 0xc1;   /* mov r9,r8   (arg5 = orig r8) */
    *p++ = 0x4d; *p++ = 0x89; *p++ = 0xd0;   /* mov r8,r10  (arg4 = orig r10) */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xd1;   /* mov rcx,rdx (arg3 = orig rdx) */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xf2;   /* mov rdx,rsi (arg2 = orig rsi) */
    *p++ = 0x48; *p++ = 0x89; *p++ = 0xfe;   /* mov rsi,rdi (arg1 = orig rdi) */
    *p++ = 0xbf;                              /* mov edi,<nr> (arg0) */
    { uint32_t n = (uint32_t)nr; memcpy(p, &n, 4); p += 4; }

    *p++ = 0x48; *p++ = 0xb8;                 /* movabs rax,<policy> */
    { uint64_t f = (uint64_t)policy_fn; memcpy(p, &f, 8); p += 8; }
    *p++ = 0xff; *p++ = 0xd0;                 /* call rax */

    /* Stash the (skip,rc) result: r14 = skip (rax), r15 = rc (rdx). These
     * survive the register-restore pops (they are pushed/popped by the tail). */
    *p++ = 0x49; *p++ = 0x89; *p++ = 0xc6;   /* mov r14,rax (skip) */
    *p++ = 0x49; *p++ = 0x89; *p++ = 0xd7;   /* mov r15,rdx (rc) */

    /* H1 "nr=<n> caught" log — emitted after the policy call (the original arg
     * registers are dead now; the pops below restore them). Keeps a patched
     * non-exec site observable for the H1/H3 site-fired assertions. Saves/
     * restores r14/r15 around the write since it clobbers rax only (r14/r15 are
     * untouched by write). */
    *p++ = 0xb8; *p++ = 0x01; *p++ = 0x00; *p++ = 0x00; *p++ = 0x00; /* mov eax,1 */
    *p++ = 0xbf; *p++ = 0x02; *p++ = 0x00; *p++ = 0x00; *p++ = 0x00; /* mov edi,2 */
    *p++ = 0x48; *p++ = 0xbe;                                        /* movabs rsi */
    { uint64_t m = (uint64_t)(uintptr_t)msg; memcpy(p, &m, 8); p += 8; }
    *p++ = 0xba;                                                     /* mov edx,len */
    { uint32_t l = (uint32_t)msglen; memcpy(p, &l, 4); p += 4; }
    *p++ = 0x0f; *p++ = 0x05;                                        /* syscall */

    *p++ = 0x48; *p++ = 0x89; *p++ = 0xec;   /* mov rsp,rbp */
    *p++ = 0x5d;                              /* pop rbp */
  } else {
    /* --- NON-EXEC LOG: H1 log via write(2, msg, msglen) --- */
    *p++ = 0xb8; *p++ = 0x01; *p++ = 0x00; *p++ = 0x00; *p++ = 0x00; /* mov eax,1 */
    *p++ = 0xbf; *p++ = 0x02; *p++ = 0x00; *p++ = 0x00; *p++ = 0x00; /* mov edi,2 */
    *p++ = 0x48; *p++ = 0xbe;                                        /* movabs rsi */
    { uint64_t m = (uint64_t)(uintptr_t)msg; memcpy(p, &m, 8); p += 8; }
    *p++ = 0xba;                                                     /* mov edx,len */
    { uint32_t l = (uint32_t)msglen; memcpy(p, &l, 4); p += 4; }
    *p++ = 0x0f; *p++ = 0x05;                                        /* syscall */
    *p++ = 0x4d; *p++ = 0x31; *p++ = 0xf6;   /* xor r14,r14 (skip=0 → passthru)*/
  }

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

  /* --- passthrough OR skip: if r14 (skip) != 0, do NOT re-issue the syscall —
   * set rax = r15 (the policy's synthetic rc) and fall through to the tail.
   * Otherwise re-issue the original syscall (args live in rdi..r9). --- */
  *p++ = 0x4d; *p++ = 0x85; *p++ = 0xf6;   /* test r14,r14 */
  /* jnz +over_syscall  (skip to the "mov rax,r15" that sets the synthetic rc) */
  *p++ = 0x75; *p++ = 0x09;                /* jnz rel8 (+9: over the syscall) */
  /*   passthrough path (9 bytes): mov eax,<nr>; syscall; jmp +3 (over the
   *   synthetic-rc mov which is 3 bytes) */
  *p++ = 0xb8;                             /* mov eax, <nr> */
  { uint32_t n = (uint32_t)nr; memcpy(p, &n, 4); p += 4; }
  *p++ = 0x0f; *p++ = 0x05;                /* syscall */
  *p++ = 0xeb; *p++ = 0x03;                /* jmp rel8 (+3: over the rc mov) */
  /*   skip path (3 bytes): mov rax,r15  (rax = synthetic rc) */
  *p++ = 0x4c; *p++ = 0x89; *p++ = 0xf8;   /* mov rax,r15 */

  /* --- replay the relocatable post-syscall tail --- */
  unsigned char *tail_dst = p;
  for (unsigned long i = 0; i < tail_len; i++) *p++ = tail[i];
  /* SBI-H4c: rebase any relative branch in the copied tail (e.g. grok's
   * `call __syscall_ret`) so it reaches the same absolute target from the hook
   * page's NEW address. If a displacement cannot be re-encoded, fail the whole
   * hook (return NULL) so the site is left unpatched with a loud diagnostic
   * rather than jumping somewhere wrong on the passthrough path. */
  if (stackable_linux_relocate_window(tail_dst, (unsigned long)(uintptr_t)tail,
                                      (unsigned long)(uintptr_t)tail_dst,
                                      tail_len) != 0) {
    return (unsigned char *)0;
  }

  /* --- restore r15/r14 (the H5 scratch), preserving the target's values --- */
  *p++ = 0x41; *p++ = 0x5f;             /* pop r15 */
  *p++ = 0x41; *p++ = 0x5e;             /* pop r14 */

  /* --- jump back into the target past the patched window ---
   * NOTE: this must not clobber rax (the syscall/synthetic result the target
   * reads). Use r11 (already a syscall-clobbered scratch, popped above) as the
   * jump register instead of rax. */
  *p++ = 0x49; *p++ = 0xbb;             /* movabs r11, site + patch_len */
  { uint64_t back = (uint64_t)(site + patch_len); memcpy(p, &back, 8); p += 8; }
  *p++ = 0x41; *p++ = 0xff; *p++ = 0xe3; /* jmp r11 */

  /* The pool is mapped RWX up front (see ah_h1_hook_pool_alloc), so no
   * per-stub mprotect is needed — the bytes just written are executable. */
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

    /* Build the hook, selecting the per-nr policy:
     *   - execve/execveat        → H2/H5 exec route policy (EXEC shape);
     *   - openat/unlinkat/mkdirat/renameat/renameat2 → H5 file policy;
     *   - connect                → H5 connect-redirect policy;
     *   - everything else        → H1 log + trampoline-passthrough. */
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
      policy_fn = (unsigned long)(uintptr_t)&ah_h5_connect_policy;
      policy_kind = AH_HOOK_H5_NONEXEC;
    }
    unsigned char *hook = ah_h1_emit_stub_hook(
        site, nr, (const unsigned char *)(uintptr_t)tail_start, tail_len,
        patch_len, policy_fn, policy_kind);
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
