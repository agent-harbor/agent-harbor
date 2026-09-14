/* agentharborfs_fs_client.c — SBI-H5/F1 freestanding AgentHarborFS FsRequest client.
 *
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This is the in-tracee (post-detach, raw-syscall, libc-free, zero-DT_NEEDED)
 * client that forwards a file lifecycle (Create/Open, Write, Close, best-effort
 * Read) to a REAL AgentHarborFS interpose daemon using the authoritative
 * `agentharborfs-proto` SSZ wire — the SAME protocol the dynamic
 * `agentharborfs-interpose-shim` speaks (`remote_open`/`send_fs_request`) and the
 * `ah-remote-session-daemon` in-place FS backend serves.
 *
 * It replaces the H5 file forwarder's earlier simplified `"<op> <path>"` + 'K'
 * ack proof: bytes now actually LAND in the daemon's overlay by handle.
 *
 * ------------------------------------------------------------------------------
 * WIRE (all little-endian, 4-byte length-prefixed frames), cross-checked
 * byte-exact against agentharborfs-proto (see crates/agentharborfs-proto/tests, dumped
 * during F1 implementation):
 *
 *   Handshake (sent ONCE, first thing on the connection):
 *     u32 LE frame_len || HandshakeMessage::Handshake(HandshakeData{...})
 *     advertising the `remote` feature (the FD-less remote daemon rejects a
 *     handshake that does not). The daemon replies with an ASCII ack line
 *     ("OK remote fdless command-exec\n"); we read+discard up to newline.
 *
 *   Request::Fs((version="1", FsRequest)) — union selector 0x68 (=104):
 *     0x68 || <container(version:Vec<u8>, FsRequest)>
 *   FsRequest union inner selectors: Open=0 Create=1 Close=2 Read=3 Write=4.
 *
 *   Response::Fs(FsResponse) — union selector 0x68:
 *     0x68 || <FsResponse>
 *   FsResponse inner selectors: Handle=0 Data=1 Written=2 Attrs=3 Entries=4
 *     Ok=5 Error=6.
 *
 * SSZ container rules used here (offset-only, since every field we encode is
 * either fixed-size or a single trailing variable field): a container lays out
 * its fixed-size fields inline in declaration order; each variable-size field is
 * a 4-byte LE offset (from the container start) in the fixed section, with the
 * bytes appended after the fixed section. A `bool` is one byte (0/1). A `u64`
 * is 8 bytes LE. A `Vec<u8>` variable field is (offset in fixed section) +
 * (its raw bytes in the variable section).
 * ------------------------------------------------------------------------------
 *
 * State: a single PROCESS-GLOBAL connection (the daemon drops all handles on
 * disconnect, so Open/Write/Close for a file MUST share one connection) plus a
 * small fd->handle table so a later write(fd)/close(fd) at a DIFFERENT patched
 * syscall site can name the daemon handle minted at openat time. The synthetic
 * fd returned to the agent is a real memfd (unique, kernel-valid, invisible in
 * the workspace) so the agent's own bookkeeping stays consistent.
 */

#include <stdint.h>
#include <stddef.h>

/* From stackable_linux_bodypatch.c (vendored). */
extern long stackable_linux_raw_syscall6(long nr, long a1, long a2, long a3,
                                         long a4, long a5, long a6);

/* x86_64 syscall numbers (self-contained; independent of host headers). */
#define FSC_NR_read       0
#define FSC_NR_write      1
#define FSC_NR_close      3
#define FSC_NR_socket     41
#define FSC_NR_connect    42
#define FSC_NR_setsockopt 54
#define FSC_NR_getpid     39
#define FSC_NR_getppid    110
#define FSC_NR_getuid     102
#define FSC_NR_getgid     104
#define FSC_NR_memfd_create 319

#define FSC_AF_UNIX      1
#define FSC_SOCK_STREAM  1
#define FSC_SOL_SOCKET   1
#define FSC_SO_RCVTIMEO  20
#define FSC_SO_SNDTIMEO  21

static long fsc_sc1(long nr, long a) {
  return stackable_linux_raw_syscall6(nr, a, 0, 0, 0, 0, 0);
}
static long fsc_sc2(long nr, long a, long b) {
  return stackable_linux_raw_syscall6(nr, a, b, 0, 0, 0, 0);
}
static long fsc_sc3(long nr, long a, long b, long c) {
  return stackable_linux_raw_syscall6(nr, a, b, c, 0, 0, 0);
}

static unsigned long fsc_strlen(const char *s) {
  unsigned long n = 0;
  while (s && s[n]) n++;
  return n;
}

/* Little-endian stores. */
static void fsc_put_u32(unsigned char *p, uint32_t v) {
  p[0] = (unsigned char)(v & 0xff);
  p[1] = (unsigned char)((v >> 8) & 0xff);
  p[2] = (unsigned char)((v >> 16) & 0xff);
  p[3] = (unsigned char)((v >> 24) & 0xff);
}
static void fsc_put_u64(unsigned char *p, uint64_t v) {
  for (int i = 0; i < 8; i++) p[i] = (unsigned char)((v >> (8 * i)) & 0xff);
}
static uint32_t fsc_get_u32(const unsigned char *p) {
  return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) |
         ((uint32_t)p[3] << 24);
}
static uint64_t fsc_get_u64(const unsigned char *p) {
  uint64_t v = 0;
  for (int i = 0; i < 8; i++) v |= (uint64_t)p[i] << (8 * i);
  return v;
}

/* Build a sockaddr_un for `path` into `out` (>=110 bytes). Returns the
 * addrlen, or 0 if the path is too long. */
static unsigned long fsc_build_sockaddr_un(unsigned char *out, const char *path) {
  unsigned long plen = fsc_strlen(path);
  if (plen == 0 || plen >= 108) return 0;
  out[0] = (unsigned char)FSC_AF_UNIX; /* sun_family (u16 LE) */
  out[1] = 0;
  for (unsigned long i = 0; i < plen; i++) out[2 + i] = (unsigned char)path[i];
  out[2 + plen] = 0;
  return 2 + plen + 1;
}

/* ==========================================================================
 * Process-global connection + fd->handle table.
 * ========================================================================== */

#define FSC_MAX_HANDLES 64

struct fsc_entry {
  int   synth_fd;   /* the memfd we returned to the agent (>0 = in use) */
  uint64_t handle;  /* daemon-side handle id */
  uint64_t offset;  /* per-handle write/read cursor */
};

static int              fsc_conn_fd = -1;   /* -1 = not connected */
static int              fsc_conn_failed = 0; /* sticky: a prior connect/handshake failed */
static struct fsc_entry fsc_table[FSC_MAX_HANDLES];

/* Read exactly `n` bytes into buf; returns 1 on success, 0 on error/EOF. */
static int fsc_read_exact(int fd, unsigned char *buf, unsigned long n) {
  unsigned long got = 0;
  while (got < n) {
    long r = fsc_sc3(FSC_NR_read, fd, (long)(uintptr_t)(buf + got), (long)(n - got));
    if (r <= 0) return 0;
    got += (unsigned long)r;
  }
  return 1;
}

/* Write exactly `n` bytes; returns 1 on success, 0 on error. */
static int fsc_write_all(int fd, const unsigned char *buf, unsigned long n) {
  unsigned long sent = 0;
  while (sent < n) {
    long w = fsc_sc3(FSC_NR_write, fd, (long)(uintptr_t)(buf + sent), (long)(n - sent));
    if (w <= 0) return 0;
    sent += (unsigned long)w;
  }
  return 1;
}

/* The constant 116-byte HandshakeMessage::Handshake template, byte-exact vs
 * agentharborfs-proto (dumped during F1). The four u32 identity fields (pid, ppid,
 * uid, gid) are placeholders patched at runtime; every other byte — including
 * the `remote` feature the FD-less daemon requires — is fixed. */
static const unsigned char FSC_HS_TEMPLATE[116] = {
  0x00,0x18,0x00,0x00,0x00,0x19,0x00,0x00,0x00,0x45,0x00,0x00,
  0x00,0x68,0x00,0x00,0x00,0x72,0x00,0x00,0x00,0x73,0x00,0x00,
  0x00,0x31,0x0c,0x00,0x00,0x00,0x14,0x00,0x00,0x00,0x15,0x00,
  0x00,0x00,0x61,0x68,0x2d,0x68,0x35,0x2d,0x66,0x73,0x30,0x08,
  0x00,0x00,0x00,0x11,0x00,0x00,0x00,0x68,0x61,0x6e,0x64,0x73,
  0x68,0x61,0x6b,0x65,0x72,0x65,0x6d,0x6f,0x74,0x65,0xdd,0xcc,
  0xbb,0xaa,0x44,0x33,0x22,0x11,0x88,0x77,0x66,0x55,0xcc,0xbb,
  0xaa,0x99,0x18,0x00,0x00,0x00,0x1e,0x00,0x00,0x00,0x2f,0x61,
  0x67,0x65,0x6e,0x74,0x61,0x67,0x65,0x6e,0x74,0x08,0x00,0x00,
  0x00,0x09,0x00,0x00,0x00,0x00,0x00,0x30
};
/* Byte offsets (within the frame body) of the pid/ppid/uid/gid u32 fields. */
#define FSC_HS_OFF_PID  70
#define FSC_HS_OFF_PPID 74
#define FSC_HS_OFF_UID  78
#define FSC_HS_OFF_GID  82

/* Perform the handshake on a freshly-connected fd. Returns 1 on success. */
static int fsc_do_handshake(int fd) {
  unsigned char frame[4 + sizeof(FSC_HS_TEMPLATE)];
  fsc_put_u32(frame, (uint32_t)sizeof(FSC_HS_TEMPLATE));
  for (unsigned long i = 0; i < sizeof(FSC_HS_TEMPLATE); i++)
    frame[4 + i] = FSC_HS_TEMPLATE[i];
  /* Patch the live process identity into the fixed placeholder slots. */
  fsc_put_u32(frame + 4 + FSC_HS_OFF_PID,  (uint32_t)fsc_sc1(FSC_NR_getpid, 0));
  fsc_put_u32(frame + 4 + FSC_HS_OFF_PPID, (uint32_t)fsc_sc1(FSC_NR_getppid, 0));
  fsc_put_u32(frame + 4 + FSC_HS_OFF_UID,  (uint32_t)fsc_sc1(FSC_NR_getuid, 0));
  fsc_put_u32(frame + 4 + FSC_HS_OFF_GID,  (uint32_t)fsc_sc1(FSC_NR_getgid, 0));

  if (!fsc_write_all(fd, frame, sizeof(frame))) return 0;

  /* Read the ASCII ack line up to '\n' (bounded). A leading 'E' ("ERR ...") is
   * a rejection. */
  unsigned char c = 0;
  int first = -1;
  for (int i = 0; i < 256; i++) {
    long r = fsc_sc3(FSC_NR_read, fd, (long)(uintptr_t)&c, 1);
    if (r != 1) return 0;
    if (first < 0) first = c;
    if (c == '\n') break;
  }
  return first == 'O'; /* "OK ..." */
}

/* Connect (once) to the interpose socket and handshake. Returns the connected
 * fd, or -1 on any failure (sticky: a failure disables further attempts so a
 * broken daemon does not cost a connect() per intercepted syscall). */
static int fsc_get_conn(const char *sock_path) {
  if (fsc_conn_fd >= 0) return fsc_conn_fd;
  if (fsc_conn_failed) return -1;
  if (!sock_path || !sock_path[0]) { fsc_conn_failed = 1; return -1; }

  long fd = stackable_linux_raw_syscall6(FSC_NR_socket, FSC_AF_UNIX,
                                         FSC_SOCK_STREAM, 0, 0, 0, 0);
  if (fd < 0) { fsc_conn_failed = 1; return -1; }

  long tv[2]; tv[0] = 2; tv[1] = 0; /* 2s send/recv timeout */
  (void)stackable_linux_raw_syscall6(FSC_NR_setsockopt, fd, FSC_SOL_SOCKET,
                                     FSC_SO_RCVTIMEO, (long)(uintptr_t)tv,
                                     (long)sizeof(tv), 0);
  (void)stackable_linux_raw_syscall6(FSC_NR_setsockopt, fd, FSC_SOL_SOCKET,
                                     FSC_SO_SNDTIMEO, (long)(uintptr_t)tv,
                                     (long)sizeof(tv), 0);

  unsigned char sa[128];
  unsigned long sa_len = fsc_build_sockaddr_un(sa, sock_path);
  if (sa_len == 0 ||
      stackable_linux_raw_syscall6(FSC_NR_connect, fd, (long)(uintptr_t)sa,
                                   (long)sa_len, 0, 0, 0) < 0 ||
      !fsc_do_handshake((int)fd)) {
    (void)fsc_sc1(FSC_NR_close, fd);
    fsc_conn_failed = 1;
    return -1;
  }
  fsc_conn_fd = (int)fd;
  return fsc_conn_fd;
}

/* ==========================================================================
 * SSZ request encoders + one round-trip.
 *
 * Each encoder writes the FULL frame (4-byte LE length prefix + body) into
 * `buf` and returns its total length. `buf` must be large enough for the path/
 * data payload (callers size it).
 * ========================================================================== */

/* Common Request::Fs container prefix, given the encoded inner FsRequest body
 * (`fs`, `fs_len`). Writes: [4-byte frame len][0x68][off8=8][off9=9]["1"]
 * [inner FsRequest bytes]. Returns total frame length. */
static unsigned long fsc_frame_request_fs(unsigned char *buf,
                                          const unsigned char *fs,
                                          unsigned long fs_len) {
  /* body = 0x68 || container(version, FsRequest)
   *   container fixed section = two 4-byte offsets (version @8, FsRequest @9)
   *   version bytes ("1", 1 byte) then FsRequest bytes. */
  unsigned long body = 1 /*0x68*/ + 8 /*offsets*/ + 1 /*"1"*/ + fs_len;
  fsc_put_u32(buf, (uint32_t)body);
  unsigned char *p = buf + 4;
  *p++ = 0x68;                 /* Request::Fs selector */
  fsc_put_u32(p, 8); p += 4;   /* offset to version */
  fsc_put_u32(p, 9); p += 4;   /* offset to FsRequest */
  *p++ = 0x31;                 /* version = "1" */
  for (unsigned long i = 0; i < fs_len; i++) *p++ = fs[i];
  return 4 + body;
}

/* FsRequest::Create(FsCreateRequest{path, read, write}) inner bytes into `dst`.
 * Layout: 0x01 || [off=6][read:u8][write:u8][path bytes]. Returns inner len. */
static unsigned long fsc_enc_create(unsigned char *dst, const char *path,
                                    int rd, int wr) {
  unsigned long plen = fsc_strlen(path);
  unsigned char *p = dst;
  *p++ = 0x01;                 /* FsRequest::Create */
  fsc_put_u32(p, 6); p += 4;   /* offset to path (4+1+1) */
  *p++ = (unsigned char)(rd ? 1 : 0);
  *p++ = (unsigned char)(wr ? 1 : 0);
  for (unsigned long i = 0; i < plen; i++) *p++ = (unsigned char)path[i];
  return 1 + 6 + plen;
}

/* FsRequest::Open(FsOpenRequest{path, read, write, truncate}) inner bytes.
 * Layout: 0x00 || [off=7][read:u8][write:u8][trunc:u8][path]. */
static unsigned long fsc_enc_open(unsigned char *dst, const char *path,
                                  int rd, int wr, int tr) {
  unsigned long plen = fsc_strlen(path);
  unsigned char *p = dst;
  *p++ = 0x00;                 /* FsRequest::Open */
  fsc_put_u32(p, 7); p += 4;   /* offset to path (4+1+1+1) */
  *p++ = (unsigned char)(rd ? 1 : 0);
  *p++ = (unsigned char)(wr ? 1 : 0);
  *p++ = (unsigned char)(tr ? 1 : 0);
  for (unsigned long i = 0; i < plen; i++) *p++ = (unsigned char)path[i];
  return 1 + 7 + plen;
}

/* FsRequest::Write(FsWriteRequest{handle:u64, offset:u64, data:Vec<u8>}).
 * Layout: 0x04 || [handle:u64][offset:u64][data_off=20:u32][data bytes]. */
static unsigned long fsc_enc_write(unsigned char *dst, uint64_t handle,
                                   uint64_t offset, const unsigned char *data,
                                   unsigned long dlen) {
  unsigned char *p = dst;
  *p++ = 0x04;                 /* FsRequest::Write */
  fsc_put_u64(p, handle); p += 8;
  fsc_put_u64(p, offset); p += 8;
  fsc_put_u32(p, 20); p += 4;  /* data offset (8+8+4) */
  for (unsigned long i = 0; i < dlen; i++) *p++ = data[i];
  return 1 + 8 + 8 + 4 + dlen;
}

/* FsRequest::Close(FsCloseRequest{handle:u64}). Layout: 0x02 || [handle:u64]. */
static unsigned long fsc_enc_close(unsigned char *dst, uint64_t handle) {
  dst[0] = 0x02;               /* FsRequest::Close */
  fsc_put_u64(dst + 1, handle);
  return 1 + 8;
}

/* FsRequest::Unlink(FsUnlinkRequest{path})  → 0x07 || [off=4][path]
 * FsRequest::Mkdir (FsMkdirRequest {path})  → 0x06 || [off=4][path]
 * (single trailing Vec<u8> field: its offset is 4, then the bytes). */
static unsigned long fsc_enc_pathop(unsigned char *dst, unsigned char sel,
                                    const char *path) {
  unsigned long plen = fsc_strlen(path);
  unsigned char *p = dst;
  *p++ = sel;
  fsc_put_u32(p, 4); p += 4;   /* offset to path */
  for (unsigned long i = 0; i < plen; i++) *p++ = (unsigned char)path[i];
  return 1 + 4 + plen;
}

/* FsRequest::Read(FsReadRequest{handle:u64, offset:u64, len:usize(u64)}).
 * Layout: 0x03 || [handle:u64][offset:u64][len:u64]. */
static unsigned long fsc_enc_read(unsigned char *dst, uint64_t handle,
                                  uint64_t offset, uint64_t len) {
  unsigned char *p = dst;
  *p++ = 0x03;                 /* FsRequest::Read */
  fsc_put_u64(p, handle); p += 8;
  fsc_put_u64(p, offset); p += 8;
  fsc_put_u64(p, len); p += 8;
  return 1 + 24;
}

/* Send a fully-framed request and read one framed Response::Fs into `rbuf`
 * (capacity `rcap`). On success sets *rlen to the RESPONSE BODY length (past the
 * 4-byte prefix) and returns 1; the body begins with 0x68 then the FsResponse.
 * Returns 0 on any transport error. */
static int fsc_round_trip(int fd, const unsigned char *frame, unsigned long flen,
                          unsigned char *rbuf, unsigned long rcap,
                          unsigned long *rlen) {
  if (!fsc_write_all(fd, frame, flen)) return 0;
  unsigned char lenbuf[4];
  if (!fsc_read_exact(fd, lenbuf, 4)) return 0;
  unsigned long n = fsc_get_u32(lenbuf);
  if (n < 2 || n > rcap) return 0;
  if (!fsc_read_exact(fd, rbuf, n)) return 0;
  *rlen = n;
  return 1;
}

/* ==========================================================================
 * Public policy hooks (called from ah_h5_file_policy in h1_installer.c).
 *
 * Return convention mirrors ah_h5_ctl but is split into two out-params so this
 * file needs no shared struct with the installer: *skip=1 means "do NOT re-issue
 * the local syscall, use *rc as the result"; *skip=0 means passthrough.
 * ========================================================================== */

/* Find a free table slot, or -1. */
static int fsc_table_alloc(void) {
  for (int i = 0; i < FSC_MAX_HANDLES; i++)
    if (fsc_table[i].synth_fd <= 0) return i;
  return -1;
}
/* Find the slot owning synth fd `fd`, or -1. */
static int fsc_table_find(int fd) {
  for (int i = 0; i < FSC_MAX_HANDLES; i++)
    if (fsc_table[i].synth_fd == fd) return i;
  return -1;
}

/* Mint a unique kernel-valid fd (a memfd — invisible in the workspace) to hand
 * back to the agent as the synthetic handle. Falls back to -1 on failure. */
static int fsc_mint_fd(void) {
  const char name[] = "ah-h5-fs";
  long fd = fsc_sc2(FSC_NR_memfd_create, (long)(uintptr_t)name, 0);
  return (fd >= 0) ? (int)fd : -1;
}

/* Forward an openat with write intent under the interpose prefix to the daemon:
 * Create (O_CREAT) or Open, record (synth_fd -> handle), return the synth fd.
 * On any failure sets *skip=0 (passthrough to the local FS). On success sets
 * *skip=1 and *rc=<synth fd>. `flags` are the raw openat flags. */
void fsc_openat_forward(const char *sock, const char *path, long flags,
                        long *skip, long *rc);
void fsc_openat_forward(const char *sock, const char *path, long flags,
                        long *skip, long *rc) {
  *skip = 0; *rc = 0;
  int fd = fsc_get_conn(sock);
  if (fd < 0) return;

  int wr = (flags & (0x1 /*O_WRONLY*/ | 0x2 /*O_RDWR*/)) != 0;
  int rd = (flags & 0x1) == 0; /* O_RDONLY or O_RDWR */
  int want_create = (flags & 0x40 /*O_CREAT*/) != 0;
  int want_trunc  = (flags & 0x200 /*O_TRUNC*/) != 0;

  unsigned long plen = fsc_strlen(path);
  /* Frame buffer: 4 + 0x68 + 8 offs + 1 ver + inner(<= 1+7+plen). */
  unsigned char stackbuf[4096];
  unsigned char *reqbuf = stackbuf;
  unsigned long need = 4 + 1 + 8 + 1 + 1 + 8 + plen + 16;
  if (need > sizeof(stackbuf)) return; /* path absurdly long: passthrough */

  unsigned char inner[2048];
  if (plen + 16 > sizeof(inner)) return;
  unsigned long ilen = want_create ? fsc_enc_create(inner, path, rd, wr)
                                   : fsc_enc_open(inner, path, rd, wr, want_trunc);
  unsigned long flen = fsc_frame_request_fs(reqbuf, inner, ilen);

  unsigned char rbuf[512];
  unsigned long rlen = 0;
  if (!fsc_round_trip(fd, reqbuf, flen, rbuf, sizeof(rbuf), &rlen)) return;
  /* rbuf[0]=0x68 (Response::Fs), rbuf[1]=FsResponse selector. */
  if (rlen < 2 || rbuf[0] != 0x68) return;

  if (rbuf[1] == 0x00 /*Handle*/) {
    if (rlen < 2 + 8) return;
    uint64_t handle = fsc_get_u64(rbuf + 2);
    int slot = fsc_table_alloc();
    if (slot < 0) return; /* table full: passthrough (rare) */
    int synth = fsc_mint_fd();
    if (synth < 0) return;
    fsc_table[slot].synth_fd = synth;
    fsc_table[slot].handle = handle;
    fsc_table[slot].offset = 0;
    *skip = 1; *rc = synth;
    return;
  }
  /* Create on an existing file returns Error(EEXIST); absent O_EXCL, retry as a
   * plain Open (matching open(2)). */
  if (rbuf[1] == 0x06 /*Error*/ && want_create && (flags & 0x80 /*O_EXCL*/) == 0) {
    ilen = fsc_enc_open(inner, path, rd, wr, want_trunc);
    flen = fsc_frame_request_fs(reqbuf, inner, ilen);
    if (!fsc_round_trip(fd, reqbuf, flen, rbuf, sizeof(rbuf), &rlen)) return;
    if (rlen >= 2 + 8 && rbuf[0] == 0x68 && rbuf[1] == 0x00) {
      uint64_t handle = fsc_get_u64(rbuf + 2);
      int slot = fsc_table_alloc();
      if (slot < 0) return;
      int synth = fsc_mint_fd();
      if (synth < 0) return;
      fsc_table[slot].synth_fd = synth;
      fsc_table[slot].handle = handle;
      fsc_table[slot].offset = 0;
      *skip = 1; *rc = synth;
    }
  }
  /* Any other error: passthrough (skip stays 0). */
}

/* Intercept write(fd, buf, len) when fd is one of our synthetic fds. Forwards
 * the actual bytes as FsRequest::Write and returns the daemon's written count,
 * advancing the per-handle offset. Sets *skip=1 (+*rc=n) when handled; leaves
 * *skip=0 (passthrough) when fd is NOT in our table. */
void fsc_write_forward(int fd, const unsigned char *buf, long len,
                       long *skip, long *rc);
void fsc_write_forward(int fd, const unsigned char *buf, long len,
                       long *skip, long *rc) {
  *skip = 0; *rc = 0;
  int slot = fsc_table_find(fd);
  if (slot < 0) return; /* not ours: local write */
  *skip = 1;            /* it IS our synthetic fd — never let it hit the memfd */
  if (fsc_conn_fd < 0) { *rc = -5 /*-EIO*/; return; }
  if (len < 0) { *rc = -22 /*-EINVAL*/; return; }
  if (len == 0) { *rc = 0; return; }

  /* Chunk large writes to bound the request buffer. */
  unsigned long total = 0;
  const unsigned long CHUNK = 3072;
  unsigned char reqbuf[4096];
  while (total < (unsigned long)len) {
    unsigned long take = (unsigned long)len - total;
    if (take > CHUNK) take = CHUNK;
    unsigned char inner[4096];
    unsigned long ilen = fsc_enc_write(inner, fsc_table[slot].handle,
                                       fsc_table[slot].offset, buf + total, take);
    unsigned long flen = fsc_frame_request_fs(reqbuf, inner, ilen);
    unsigned char rbuf[64];
    unsigned long rlen = 0;
    if (!fsc_round_trip(fsc_conn_fd, reqbuf, flen, rbuf, sizeof(rbuf), &rlen)) {
      if (total > 0) { *rc = (long)total; return; }
      *rc = -5; return;
    }
    if (rlen < 2 + 8 || rbuf[0] != 0x68 || rbuf[1] != 0x02 /*Written*/) {
      if (total > 0) { *rc = (long)total; return; }
      *rc = -5; return;
    }
    uint64_t n = fsc_get_u64(rbuf + 2);
    fsc_table[slot].offset += n;
    total += n;
    if (n < take) break; /* short write */
  }
  *rc = (long)total;
}

/* Best-effort read(fd, buf, len) forwarding for a synthetic fd
 * (FsRequest::Read). Sets *skip=1 (+*rc=n bytes read, 0 at EOF) when handled;
 * passthrough (skip=0) when fd is not ours. */
void fsc_read_forward(int fd, unsigned char *buf, long len, long *skip, long *rc);
void fsc_read_forward(int fd, unsigned char *buf, long len, long *skip, long *rc) {
  *skip = 0; *rc = 0;
  int slot = fsc_table_find(fd);
  if (slot < 0) return;
  *skip = 1;
  if (fsc_conn_fd < 0) { *rc = -5; return; }
  if (len <= 0) { *rc = 0; return; }
  unsigned long want = (unsigned long)len;
  if (want > 3072) want = 3072;
  unsigned char inner[25];
  unsigned long ilen = fsc_enc_read(inner, fsc_table[slot].handle,
                                    fsc_table[slot].offset, want);
  unsigned char req2[128];
  unsigned long flen = fsc_frame_request_fs(req2, inner, ilen);
  unsigned char rbuf[4096];
  unsigned long rlen = 0;
  if (!fsc_round_trip(fsc_conn_fd, req2, flen, rbuf, sizeof(rbuf), &rlen)) {
    *rc = -5; return;
  }
  /* FsResponse::Data{data:Vec<u8>}: 0x68 0x01 [off=4][bytes]. */
  if (rlen < 2 || rbuf[0] != 0x68 || rbuf[1] != 0x01 /*Data*/) { *rc = -5; return; }
  if (rlen < 2 + 4) { *rc = 0; return; }
  /* data is the single trailing Vec: its bytes run from (2+4) to end. */
  unsigned long dlen = rlen - (2 + 4);
  for (unsigned long i = 0; i < dlen; i++) buf[i] = rbuf[2 + 4 + i];
  fsc_table[slot].offset += dlen;
  *rc = (long)dlen;
}

/* Forward a prefix-scoped metadata mutation (mkdirat → Mkdir, unlinkat →
 * Unlink) to the daemon. `sel` is the FsRequest inner selector (0x06 Mkdir /
 * 0x07 Unlink). On an Ok/Handle-less success sets *skip=1,*rc=0; on transport
 * failure passthrough (*skip=0). */
void fsc_pathop_forward(const char *sock, unsigned char sel, const char *path,
                        long *skip, long *rc);
void fsc_pathop_forward(const char *sock, unsigned char sel, const char *path,
                        long *skip, long *rc) {
  *skip = 0; *rc = 0;
  int fd = fsc_get_conn(sock);
  if (fd < 0) return;
  unsigned long plen = fsc_strlen(path);
  if (plen + 16 > 2048) return;
  unsigned char inner[2048];
  unsigned long ilen = fsc_enc_pathop(inner, sel, path);
  unsigned char reqbuf[4096];
  unsigned long flen = fsc_frame_request_fs(reqbuf, inner, ilen);
  unsigned char rbuf[256];
  unsigned long rlen = 0;
  if (!fsc_round_trip(fd, reqbuf, flen, rbuf, sizeof(rbuf), &rlen)) return;
  if (rlen < 2 || rbuf[0] != 0x68) return;
  /* Ok (0x05) → success skip. Error (0x06) → set the daemon errno and still
   * skip (the local FS must not see a prefix-scoped mutation). */
  if (rbuf[1] == 0x05 /*Ok*/) { *skip = 1; *rc = 0; return; }
  if (rbuf[1] == 0x06 /*Error*/) {
    *skip = 1;
    /* FsErrorResponse{error:Vec<u8>, code:Option<u32>}: parse code if present
     * for a faithful errno; else generic EIO. Best-effort — on any doubt EIO. */
    *rc = -5;
    return;
  }
  /* Unexpected variant: passthrough. */
}

/* Intercept close(fd) for a synthetic fd: FsRequest::Close, drop the mapping,
 * close the memfd, return 0. Sets *skip=1 when handled; passthrough otherwise. */
void fsc_close_forward(int fd, long *skip, long *rc);
void fsc_close_forward(int fd, long *skip, long *rc) {
  *skip = 0; *rc = 0;
  int slot = fsc_table_find(fd);
  if (slot < 0) return; /* not ours: local close */
  *skip = 1; *rc = 0;
  if (fsc_conn_fd >= 0) {
    unsigned char inner[9];
    unsigned long ilen = fsc_enc_close(inner, fsc_table[slot].handle);
    unsigned char reqbuf[64];
    unsigned long flen = fsc_frame_request_fs(reqbuf, inner, ilen);
    unsigned char rbuf[64];
    unsigned long rlen = 0;
    (void)fsc_round_trip(fsc_conn_fd, reqbuf, flen, rbuf, sizeof(rbuf), &rlen);
    /* Ok / Error alike: we still drop the local mapping. */
  }
  /* Reap the memfd we minted so the agent's fd number is truly released. */
  (void)fsc_sc1(FSC_NR_close, fsc_table[slot].synth_fd);
  fsc_table[slot].synth_fd = 0;
  fsc_table[slot].handle = 0;
  fsc_table[slot].offset = 0;
}
