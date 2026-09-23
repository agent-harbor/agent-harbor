/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.c Stage A part 2: macOS SkyLight session create/release roundtrip, plus
 * the off-console-visibility and clean-teardown experiments that close M0.c's
 * two open questions (Q1: can a session be created OFF-console? Q2: can a
 * created session be released cleanly?).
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
 * constructor. Creating a login session with the default (foreground)
 * visibility PREEMPTS THE CONSOLE (it is Fast User Switching) and must never
 * run on a workstation with an interactive user. Two guards are required
 * before any mutating call:
 *   - env AH_SKYLIGHT_VM_ONLY_I_UNDERSTAND=1
 *   - argv flag --i-am-on-a-disposable-vm
 * Without both it prints a refusal and exits without touching WindowServer.
 *
 * ---------------------------------------------------------------------------
 * ABI, recovered by disassembling the SkyLight text (bytes read out of the
 * live dyld shared cache — SkyLight has no on-disk dylib on this OS — and
 * disassembled with otool via a `.incbin` wrapper) on macOS 26.5 / arm64.
 *
 *   CGError SLSCreateLoginSession(uint32_t *outSessionID);
 *       ONE out-pointer arg. Body: check x0!=NULL, then tail into the shared
 *       create path with data=NULL (a fixed static blob), x1=0, x2=0, and
 *       visibility w3=1. Stores the 32-bit result through the pointer; returns
 *       0 on success or 1000 (kCGErrorFailure) when the inner call yields 0.
 *       So it is exactly the no-data / visibility==1 wrapper.
 *
 *   CGError SLSCreateLoginSessionWithDataAndVisibility(
 *       const void *data, size_t len, int visibility,
 *       uint32_t *outSessionID, uint64_t reserved0);
 *       FIVE args. Body: if outSessionID(x3)==NULL -> error; if reserved(x4)!=0
 *       -> error; (data,len) are turned into an object by an internal helper;
 *       then it calls the SAME shared create path as SLSCreateLoginSession with
 *       visibility passed straight through as w3, and stores the result to *out.
 *
 *   The shared create path treats `visibility` (w3) as a BITMASK, tested one
 *   bit at a time (tbz w20,#0 / tbz w20,#1) to decide which keys to add to the
 *   WindowServer create message:
 *       bit 0 (value 1) -> sets  "foreground" = true   <-- brings the new
 *                          session to the foreground, i.e. TAKES THE CONSOLE.
 *                          This is the bit SLSCreateLoginSession hardcodes.
 *       bit 1 (value 2) -> sets  "no transition" = true (suppress FUS anim).
 *   visibility == 0 sets neither, so it is the candidate for OFF-CONSOLE
 *   creation: the session is created without the "foreground" request.
 *
 *   CGError SLSReleaseSession(uint32_t sessionID);
 *       Sends a WindowServer message keyed "cgsid" = sessionID (the correct,
 *       by-id release path), but ALWAYS returns 0 — its return carries no
 *       success signal, so success must be read from SLSCopySessionList.
 *
 *   CGError SLSSessionReleaseSessionID(uint32_t, void *owner);
 *       The second arg is an OBJECT pointer (moved into x0 and dereferenced),
 *       NOT a flags word. Its message carries "transition"/"cube" — it is a
 *       switch-with-animation, not a plain release. Calling it with a 0 second
 *       arg (as the earlier roundtrip did) operates on NULL and no-ops; this
 *       is why the (id,0) fallback had no effect.
 *
 *   CGError SLSSwitchConsoleToSession(uint32_t sessionID);
 *       Switches the console to sessionID (Fast User Switching primitive).
 *       Also returns 0 unconditionally. Used here to switch the console back
 *       to the original user session before releasing a created one.
 *
 *   CFArrayRef SLSCopySessionList(void);   int SLSMainConnectionID(void);
 * ---------------------------------------------------------------------------
 *
 * Invocation:
 *   macos_skylight_session_roundtrip_vmonly --i-am-on-a-disposable-vm [opts]
 *     --visibility N      create via SLSCreateLoginSessionWithDataAndVisibility
 *                         with visibility=N (0 = off-console candidate). When
 *                         omitted, uses the original SLSCreateLoginSession
 *                         (equivalent to visibility=1) so old behaviour is kept.
 *     --switch-back       if release does not shrink the list, switch the
 *                         console back to the original session and retry release.
 *     --hold SECONDS      after a successful create, keep the session alive for
 *                         SECONDS before releasing it. Stage B needs the created
 *                         session to still exist while a *separate* process
 *                         inspects it (launchctl print gui/<uid>, the session
 *                         list, loginwindow's state); without this the session
 *                         is released before anything can look at it.
 *     --no-release        skip the release entirely and exit with the session
 *                         still up. This is the Stage B persistence control:
 *                         the session must outlive the creating process and the
 *                         SSH connection that started it.
 */
#include <CoreFoundation/CoreFoundation.h>
#include <dlfcn.h>
#include <setjmp.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static const char *const kSkyLightPath =
    "/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";

typedef int32_t CGError;
typedef CFArrayRef (*copy_session_list_fn)(void);
typedef CGError (*create_login_session_fn)(uint32_t *);
typedef CGError (*create_login_vis_fn)(const void *, size_t, int, uint32_t *,
                                       uint64_t);
typedef CGError (*release_session_fn)(uint32_t);
typedef CGError (*release_session_id_fn)(uint32_t, uint64_t);
typedef CGError (*switch_console_fn)(uint32_t);
typedef int (*main_connection_fn)(void);

static copy_session_list_fn g_copy_list = NULL;

/* Enumerate sessions. Fills ids[] with kCGSSessionIDKey values (up to cap),
 * prints one line per session, and reports (via *console_id, if non-NULL) the
 * id of the session currently holding the console. Returns the count, or -1. */
/* `tag` may be NULL, which enumerates silently. The release poll needs to
 * re-read the list once a second without emitting a screenful of duplicate
 * session dumps. */
static long enumerate(const char *tag, uint32_t *ids, long cap,
                      uint32_t *console_id) {
  if (console_id) *console_id = 0;
  CFArrayRef list = g_copy_list();
  if (list == NULL) {
    if (tag) printf("%s ENUMERATE null\n", tag);
    return -1;
  }
  if (CFGetTypeID(list) != CFArrayGetTypeID()) {
    if (tag) printf("%s ENUMERATE not-an-array\n", tag);
    CFRelease(list);
    return -1;
  }
  CFIndex count = CFArrayGetCount(list);
  if (tag) printf("%s SESSION-COUNT %ld\n", tag, (long)count);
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
      if (on_console == 1 && console_id && sid >= 0)
        *console_id = (uint32_t)sid;
    }
    if (tag)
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
  const char msg[] = "CALL TIMED-OUT reason=entry-point-did-not-return "
                     "(windowserver-likely-wedged)\n";
  write(STDOUT_FILENO, msg, sizeof(msg) - 1);
  _exit(42);
}

/* Seconds to wait for the post-release shrink. WindowServer reaps an
 * off-console session asynchronously: measured at +6.04s and +6.07s on
 * macOS 26.5 across two independent runs. Reading the count synchronously
 * right after the call is what made an earlier run of this probe conclude
 * teardown had failed, so poll rather than sample once. */
#define RELEASE_POLL_SECONDS 30

/* Run release(target), then poll the session list until it returns to
 * baseline or the deadline passes, and report the verdict with the observed
 * latency. Returns the final count. */
static long try_release(release_session_fn release, uint32_t target,
                        long baseline, const char *tag) {
  printf("RELEASE-CALL(%s) ATTEMPTING SLSReleaseSession(%u)\n", tag, target);
  fflush(stdout);
  if (sigsetjmp(g_jmp, 1) == 0) {
    alarm(25);
    CGError rrc = release(target);
    alarm(0);
    printf("RELEASE-CALL(%s) RETURNED rc=%d\n", tag, rrc);
  } else {
    alarm(0);
    printf("RELEASE-CALL(%s) CRASHED signal=%d\n", tag, (int)g_signal);
  }
  fflush(stdout);

  uint32_t ids[64];
  long n = enumerate("AFTER-RELEASE", ids, 64, NULL);
  double waited = 0.0;
  /* `rc` is not a success signal — SLSReleaseSession returns 0 whatever
   * happens — so the shrink is the only evidence that the reap landed. */
  for (int i = 0; i < RELEASE_POLL_SECONDS && n != baseline; i++) {
    sleep(1);
    waited += 1.0;
    n = enumerate(NULL, ids, 64, NULL);
  }
  if (n == baseline) {
    printf("RELEASE-VERDICT(%s) final=%ld baseline=%ld shrunk=yes "
           "after=%.0fs\n",
           tag, n, baseline, waited);
  } else {
    printf("RELEASE-VERDICT(%s) final=%ld baseline=%ld shrunk=no "
           "waited=%ds\n",
           tag, n, baseline, RELEASE_POLL_SECONDS);
  }
  return n;
}

int main(int argc, char **argv) {
  bool acknowledged = false;
  bool use_vis = false;
  int visibility = 0;
  bool switch_back = false;
  int hold_seconds = 0;
  bool no_release = false;
  for (int i = 1; i < argc; i++) {
    if (strcmp(argv[i], "--i-am-on-a-disposable-vm") == 0) acknowledged = true;
    else if (strcmp(argv[i], "--switch-back") == 0) switch_back = true;
    else if (strcmp(argv[i], "--no-release") == 0) no_release = true;
    else if (strcmp(argv[i], "--hold") == 0 && i + 1 < argc) {
      hold_seconds = (int)strtol(argv[++i], NULL, 0);
    }
    else if (strcmp(argv[i], "--visibility") == 0 && i + 1 < argc) {
      use_vis = true;
      visibility = (int)strtol(argv[++i], NULL, 0);
    }
  }
  const char *env = getenv("AH_SKYLIGHT_VM_ONLY_I_UNDERSTAND");
  bool env_ok = env && strcmp(env, "1") == 0;

  printf("ROUNDTRIP macos-skylight-session stage=A-part2 mode=MUTATING\n");
  if (use_vis)
    printf("CONFIG constructor=SLSCreateLoginSessionWithDataAndVisibility "
           "visibility=%d switchBack=%s\n",
           visibility, switch_back ? "yes" : "no");
  else
    printf("CONFIG constructor=SLSCreateLoginSession (visibility=1 hardcoded) "
           "switchBack=%s\n",
           switch_back ? "yes" : "no");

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
  create_login_vis_fn create_vis = (create_login_vis_fn)dlsym(
      sky, "SLSCreateLoginSessionWithDataAndVisibility");
  release_session_fn release =
      (release_session_fn)dlsym(sky, "SLSReleaseSession");
  switch_console_fn switch_console =
      (switch_console_fn)dlsym(sky, "SLSSwitchConsoleToSession");
  main_connection_fn main_conn =
      (main_connection_fn)dlsym(sky, "SLSMainConnectionID");
  printf("RESOLVED copyList=%p create=%p createVis=%p release=%p "
         "switchConsole=%p mainConn=%p\n",
         (void *)g_copy_list, (void *)create, (void *)create_vis,
         (void *)release, (void *)switch_console, (void *)main_conn);
  if (!g_copy_list || (use_vis ? !create_vis : !create)) {
    printf("ABORT required-symbols-missing\n");
    return 1;
  }

  if (main_conn) {
    int cid = main_conn();
    printf("MAIN-CONNECTION-ID %d\n", cid);
  }

  uint32_t before_ids[64];
  uint32_t before_console = 0;
  long before = enumerate("BEFORE", before_ids, 64, &before_console);
  printf("BEFORE-CONSOLE id=%u\n", before_console);

  signal(SIGSEGV, on_fatal);
  signal(SIGBUS, on_fatal);
  signal(SIGILL, on_fatal);
  signal(SIGALRM, on_alarm);

  uint32_t new_sid = 0xFFFFFFFFu;
  CGError rc = -12345;
  if (sigsetjmp(g_jmp, 1) == 0) {
    if (use_vis) {
      printf("CREATE-CALL ATTEMPTING "
             "SLSCreateLoginSessionWithDataAndVisibility(NULL,0,%d,&sid,0)\n",
             visibility);
      fflush(stdout);
      alarm(25);
      rc = create_vis(NULL, 0, visibility, &new_sid, 0);
      alarm(0);
    } else {
      printf("CREATE-CALL ATTEMPTING SLSCreateLoginSession(&sid)\n");
      fflush(stdout);
      alarm(25);
      rc = create(&new_sid);
      alarm(0);
    }
    printf("CREATE-CALL RETURNED rc=%d (0x%x) newSessionID=%u (0x%x)\n", rc, rc,
           new_sid, new_sid);
  } else {
    alarm(0);
    printf("CREATE-CALL CRASHED signal=%d\n", (int)g_signal);
  }
  fflush(stdout);

  uint32_t after_ids[64];
  uint32_t after_console = 0;
  long after = enumerate("AFTER-CREATE", after_ids, 64, &after_console);
  printf("AFTER-CONSOLE id=%u\n", after_console);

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

  /* Q1: did the created session come up OFF-console (original kept it)? */
  uint32_t target = (new_sid != 0 && new_sid != 0xFFFFFFFFu) ? new_sid : created_id;
  bool created_off_console =
      grew && after_console != 0 && after_console != target &&
      after_console == before_console;
  bool created_took_console = grew && after_console == target;
  printf("OFFCONSOLE-VERDICT createdId=%u afterConsole=%u beforeConsole=%u "
         "createdTookConsole=%s originalKeptConsole=%s\n",
         target, after_console, before_console,
         created_took_console ? "yes" : "no",
         created_off_console ? "yes" : "no");

  /* Q2: teardown. Try SLSReleaseSession(id) first. If that does not shrink and
   * --switch-back was requested, switch the console back to the original
   * session and retry (a session that currently holds the console cannot be
   * released). */
  /* Stage B: keep the session up long enough for another process to look at
   * it, and optionally leave it up entirely. Announce the id first so an
   * observer tailing this output knows what to inspect. */
  if (grew && target != 0 && hold_seconds > 0) {
    printf("HOLDING sessionId=%u seconds=%d\n", target, hold_seconds);
    fflush(stdout);
    sleep((unsigned)hold_seconds);
    enumerate("AFTER-HOLD", after_ids, 64, &after_console);
  }
  if (grew && target != 0 && no_release) {
    printf("RELEASE-SKIPPED sessionId=%u -- left up on purpose "
           "(--no-release)\n",
           target);
    printf("ROUNDTRIP-RESULT done\n");
    dlclose(sky);
    return 0;
  }

  if (grew && target != 0 && release) {
    long n = try_release(release, target, before, "direct");
    if (n != before && switch_back && switch_console && before_console != 0) {
      printf("SWITCH-CONSOLE ATTEMPTING SLSSwitchConsoleToSession(%u)\n",
             before_console);
      fflush(stdout);
      if (sigsetjmp(g_jmp, 1) == 0) {
        alarm(25);
        CGError src = switch_console(before_console);
        alarm(0);
        printf("SWITCH-CONSOLE RETURNED rc=%d\n", src);
      } else {
        alarm(0);
        printf("SWITCH-CONSOLE CRASHED signal=%d\n", (int)g_signal);
      }
      fflush(stdout);
      uint32_t mid_ids[64];
      uint32_t mid_console = 0;
      enumerate("AFTER-SWITCH", mid_ids, 64, &mid_console);
      printf("AFTER-SWITCH-CONSOLE id=%u\n", mid_console);
      try_release(release, target, before, "after-switch");
    }
  } else {
    printf("RELEASE-CALL SKIPPED grew=%s target=%u -- nothing to release\n",
           grew ? "yes" : "no", target);
  }

  printf("ROUNDTRIP-RESULT done\n");
  dlclose(sky);
  return 0;
}
