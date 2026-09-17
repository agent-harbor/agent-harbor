/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.c Stage A part 2: macOS SkyLight session create/release roundtrip.
 *
 * Milestone test pointer: e2e_macos_private_api_session_creation_roundtrip
 *
 * !!! DISPOSABLE-VM-ONLY. THIS PROGRAM MUTATES GLOBAL WINDOWSERVER STATE. !!!
 *
 * This is the deliberately-separate, mutating counterpart to the read-only
 * macos_skylight_session_probe.c. It is NOT built by any host `just` target and
 * the read-only probe's source-level safety assertion (every mutating entry
 * point marked CALL_NEVER) does not apply to it and is not weakened by it: this
 * file is never grepped by smoke_macos_skylight_session_symbols_resolve.sh.
 *
 * Unlike the read-only probe, this binary CALLS the private session
 * constructor. Creating a login session PREEMPTS THE CONSOLE (it is Fast User
 * Switching) and must never run on a workstation with an interactive user. Two
 * guards are required before any mutating call:
 *   - env AH_SKYLIGHT_VM_ONLY_I_UNDERSTAND=1
 *   - argv flag --i-am-on-a-disposable-vm
 * Without both it prints a refusal and exits without touching WindowServer.
 *
 * Signatures, recovered by disassembling the SkyLight text (otool -tvV on the
 * function prologues) on macOS 26.5 / arm64, and confirmed by the create call:
 *   CGError SLSCreateLoginSession(uint32_t *outSessionID);
 *       ONE out-pointer arg. Internally calls the shared create path with
 *       data=NULL, visibility=1 (a fixed static blob, x1=0, x2=0, w3=1). On
 *       success returns 0 and writes the new session id to *out; on failure
 *       returns 1000 (kCGErrorFailure) and *out=0. (Confirmed: rc=0, new id.)
 *   CGError SLSCreateLoginSessionWithDataAndVisibility(
 *       const void *data, size_t len, int visibility,
 *       uint32_t *outSessionID, uint64_t reserved0);   // NOT called here
 *       5 args: (data,len) are turned into an object by an internal helper,
 *       arg3 is visibility, arg4 is the required out-pointer, arg5 must be 0.
 *   CGError SLSReleaseSession(uint32_t);            // forwards arg, ALWAYS returns 0
 *   CGError SLSSessionReleaseSessionID(uint32_t, uint64_t);  // by-id registry lookup
 *   CFArrayRef SLSCopySessionList(void);            // tail-call to the real impl
 *   int SLSMainConnectionID(void);
 *
 * Empirical result on macOS 26.5 (build 25F71), arm64, in a disposable VM:
 *   - SLSCreateLoginSession(&sid) returned 0 and produced a NEW session id;
 *     SLSCopySessionList grew from 1 to 2. The new session was uid=0
 *     (loginwindow), and it TOOK the console: the pre-existing user session
 *     flipped kCGSSessionOnConsoleKey from true to false. The created session
 *     PERSISTED after this process exited.
 *   - Neither SLSReleaseSession(sid) nor SLSSessionReleaseSessionID(sid,0)
 *     restored the baseline: both returned 0 (SLSReleaseSession returns 0
 *     unconditionally) but the session count stayed at 2. Clean teardown of a
 *     session created via SLSCreateLoginSession is UNRESOLVED.
 */
#include <CoreFoundation/CoreFoundation.h>
#include <dlfcn.h>
#include <setjmp.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static const char *const kSkyLightPath =
    "/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";

typedef int32_t CGError;
typedef CFArrayRef (*copy_session_list_fn)(void);
typedef CGError (*create_login_session_fn)(uint32_t *);
typedef CGError (*release_session_fn)(uint32_t);
typedef CGError (*release_session_id_fn)(uint32_t, uint64_t);
typedef int (*main_connection_fn)(void);

static copy_session_list_fn g_copy_list = NULL;

/* Returns the number of sessions, and fills ids[] (up to cap) with their
 * kCGSSessionIDKey values. Returns -1 if the call did not yield an array. */
static long enumerate(const char *tag, uint32_t *ids, long cap) {
  CFArrayRef list = g_copy_list();
  if (list == NULL) {
    printf("%s ENUMERATE null\n", tag);
    return -1;
  }
  if (CFGetTypeID(list) != CFArrayGetTypeID()) {
    printf("%s ENUMERATE not-an-array\n", tag);
    CFRelease(list);
    return -1;
  }
  CFIndex count = CFArrayGetCount(list);
  printf("%s SESSION-COUNT %ld\n", tag, (long)count);
  CFStringRef key = CFSTR("kCGSSessionIDKey");
  long nids = 0;
  for (CFIndex i = 0; i < count; i++) {
    CFDictionaryRef d = CFArrayGetValueAtIndex(list, i);
    long long sid = -1, auditid = -1, uid = -1;
    int on_console = -1;
    if (d && CFGetTypeID(d) == CFDictionaryGetTypeID()) {
      CFNumberRef n = CFDictionaryGetValue(d, key);
      if (n) CFNumberGetValue(n, kCFNumberLongLongType, &sid);
      CFNumberRef a = CFDictionaryGetValue(d, CFSTR("kCGSSessionAuditIDKey"));
      if (a) CFNumberGetValue(a, kCFNumberLongLongType, &auditid);
      CFNumberRef u = CFDictionaryGetValue(d, CFSTR("kCGSSessionUserIDKey"));
      if (u) CFNumberGetValue(u, kCFNumberLongLongType, &uid);
      CFBooleanRef c = CFDictionaryGetValue(d, CFSTR("kCGSSessionOnConsoleKey"));
      if (c) on_console = CFBooleanGetValue(c) ? 1 : 0;
      if (sid >= 0 && nids < cap) ids[nids++] = (uint32_t)sid;
    }
    printf("%s SESSION %ld id=%lld auditid=%lld uid=%lld onConsole=%d\n", tag,
           (long)i, sid, auditid, uid, on_console);
  }
  CFRelease(list);
  return count;
}

static sigjmp_buf g_jmp;
static volatile sig_atomic_t g_signal = 0;
static void on_fatal(int sig) {
  g_signal = sig;
  siglongjmp(g_jmp, 1);
}
static void on_alarm(int sig) {
  (void)sig;
  const char msg[] = "CREATE-CALL TIMED-OUT reason=constructor-did-not-return "
                     "(windowserver-likely-wedged)\n";
  write(STDOUT_FILENO, msg, sizeof(msg) - 1);
  _exit(42);
}

int main(int argc, char **argv) {
  bool acknowledged = false;
  for (int i = 1; i < argc; i++)
    if (strcmp(argv[i], "--i-am-on-a-disposable-vm") == 0) acknowledged = true;
  const char *env = getenv("AH_SKYLIGHT_VM_ONLY_I_UNDERSTAND");
  bool env_ok = env && strcmp(env, "1") == 0;

  printf("ROUNDTRIP macos-skylight-session stage=A-part2 mode=MUTATING\n");
  if (!acknowledged || !env_ok) {
    printf("REFUSED missing-guard env=%s flag=%s -- this program mutates "
           "WindowServer state and only runs on a disposable VM\n",
           env_ok ? "ok" : "unset", acknowledged ? "ok" : "unset");
    return 3;
  }

  void *sky = dlopen(kSkyLightPath, RTLD_LAZY | RTLD_LOCAL);
  if (!sky) {
    printf("FRAMEWORK MISSING %s\n", dlerror());
    return 1;
  }
  g_copy_list = (copy_session_list_fn)dlsym(sky, "SLSCopySessionList");
  create_login_session_fn create =
      (create_login_session_fn)dlsym(sky, "SLSCreateLoginSession");
  release_session_fn release =
      (release_session_fn)dlsym(sky, "SLSReleaseSession");
  release_session_id_fn release_by_id =
      (release_session_id_fn)dlsym(sky, "SLSSessionReleaseSessionID");
  main_connection_fn main_conn =
      (main_connection_fn)dlsym(sky, "SLSMainConnectionID");
  printf("RESOLVED copyList=%p create=%p release=%p releaseById=%p mainConn=%p\n",
         (void *)g_copy_list, (void *)create, (void *)release,
         (void *)release_by_id, (void *)main_conn);
  if (!g_copy_list || !create) {
    printf("ABORT required-symbols-missing\n");
    return 1;
  }

  if (main_conn) {
    int cid = main_conn();
    printf("MAIN-CONNECTION-ID %d\n", cid);
  }

  uint32_t before_ids[64];
  long before = enumerate("BEFORE", before_ids, 64);

  /* The create call. Guarded by an alarm so a wedge becomes a log line
   * instead of an indefinite hang, and by a fault handler so a bad prototype
   * degrades to a diagnostic. */
  signal(SIGSEGV, on_fatal);
  signal(SIGBUS, on_fatal);
  signal(SIGILL, on_fatal);
  signal(SIGALRM, on_alarm);

  uint32_t new_sid = 0xFFFFFFFFu;
  CGError rc = -12345;
  if (sigsetjmp(g_jmp, 1) == 0) {
    printf("CREATE-CALL ATTEMPTING SLSCreateLoginSession(&sid)\n");
    fflush(stdout);
    alarm(25);
    rc = create(&new_sid);
    alarm(0);
    printf("CREATE-CALL RETURNED rc=%d (0x%x) newSessionID=%u (0x%x)\n", rc, rc,
           new_sid, new_sid);
  } else {
    alarm(0);
    printf("CREATE-CALL CRASHED signal=%d\n", (int)g_signal);
  }
  fflush(stdout);

  uint32_t after_ids[64];
  long after = enumerate("AFTER-CREATE", after_ids, 64);

  /* Which id is new? */
  uint32_t created_id = 0;
  bool grew = (before >= 0 && after >= 0 && after > before);
  if (after >= 0) {
    for (long i = 0; i < after; i++) {
      bool seen = false;
      for (long j = 0; j < before; j++)
        if (after_ids[i] == before_ids[j]) seen = true;
      if (!seen) {
        created_id = after_ids[i];
        printf("NEW-SESSION-ID %u (0x%x)\n", created_id, created_id);
      }
    }
  }
  printf("CREATE-VERDICT before=%ld after=%ld grew=%s returnedId=%u\n", before,
         after, grew ? "yes" : "no", new_sid);

  /* Release, if anything looks created. Prefer the id the constructor
   * returned; fall back to a diffed id. Try SLSReleaseSession first (the entry
   * point the milestone names), then SLSSessionReleaseSessionID by id. */
  uint32_t target = (new_sid != 0 && new_sid != 0xFFFFFFFFu) ? new_sid : created_id;
  if (grew && target != 0 && release) {
    printf("RELEASE-CALL ATTEMPTING SLSReleaseSession(%u)\n", target);
    fflush(stdout);
    CGError rrc = -12345;
    if (sigsetjmp(g_jmp, 1) == 0) {
      alarm(25);
      rrc = release(target);
      alarm(0);
      printf("RELEASE-CALL RETURNED rc=%d\n", rrc);
    } else {
      alarm(0);
      printf("RELEASE-CALL CRASHED signal=%d\n", (int)g_signal);
    }
    fflush(stdout);
    uint32_t rel_ids[64];
    long rel = enumerate("AFTER-RELEASE", rel_ids, 64);
    if (rel == before) {
      printf("RELEASE-VERDICT via=SLSReleaseSession shrunk-to-baseline=%ld\n", before);
    } else if (release_by_id) {
      printf("RELEASE-CALL FALLBACK SLSSessionReleaseSessionID(%u,0)\n", target);
      fflush(stdout);
      if (sigsetjmp(g_jmp, 1) == 0) {
        alarm(25);
        CGError r2 = release_by_id(target, 0);
        alarm(0);
        printf("RELEASE-CALL(byId) RETURNED rc=%d\n", r2);
      } else {
        alarm(0);
        printf("RELEASE-CALL(byId) CRASHED signal=%d\n", (int)g_signal);
      }
      fflush(stdout);
      long rel2 = enumerate("AFTER-RELEASE-BYID", rel_ids, 64);
      printf("RELEASE-VERDICT via=byId final=%ld baseline=%ld shrunk=%s\n", rel2,
             before, rel2 == before ? "yes" : "no");
    } else {
      printf("RELEASE-VERDICT via=SLSReleaseSession final=%ld baseline=%ld shrunk=no\n",
             rel, before);
    }
  } else {
    printf("RELEASE-CALL SKIPPED grew=%s target=%u -- nothing to release\n",
           grew ? "yes" : "no", target);
  }

  printf("ROUNDTRIP-RESULT done\n");
  dlclose(sky);
  return 0;
}
