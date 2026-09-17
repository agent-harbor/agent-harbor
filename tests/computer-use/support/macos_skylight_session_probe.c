/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.c Stage A: macOS session-creation symbol probe (READ-ONLY).
 *
 * The milestone asks whether a WindowServer login session can be created
 * without a human at the keyboard.  The only candidates are private SkyLight
 * entry points, so before anything can be designed around them we have to know
 * which of the historical spellings still exist on the macOS version at hand.
 * That is what this program answers, and all it answers.
 *
 * ---------------------------------------------------------------------------
 * SAFETY CONTRACT -- read before adding anything to the symbol table below.
 * ---------------------------------------------------------------------------
 *
 * Every symbol carries a `disposition`:
 *
 *   CALL_READONLY  the function is called.  Only `Copy*` query entry points
 *                  that take no arguments and whose observable effect is a
 *                  returned CFTypeRef qualify.
 *   CALL_NEVER     the symbol is resolved and its address reported, and the
 *                  probe returns without invoking it.
 *
 * `CALL_NEVER` is not a placeholder for "not implemented yet".  The create,
 * release and switch entry points mutate global WindowServer state for the
 * whole machine: creating a login session can preempt the console session, and
 * `SLSSessionSwitchToSessionID` / `SLSSwitchConsoleToSession` are Fast User
 * Switching.  A developer workstation is the normal place this probe runs, so
 * exercising those would put an interactive user's session at risk to learn
 * something a managed, disposable test image can establish safely -- which is
 * exactly the division of labour between M0.c Stage A and Stage B.
 *
 * Resolving a symbol -- `dlsym` -- executes none of its code.  That is why the
 * line is drawn at the call and not at the lookup.
 *
 * Signature caveat: these are private symbols with no public headers.  The
 * prototype used for a `CALL_READONLY` invocation is inferred from the name, so
 * an unlucky guess could read a garbage register and fault.  Each call
 * therefore runs in a forked child; the parent reports the signal instead of
 * dying, so a bad guess degrades to a diagnostic -- and the diagnostic is
 * itself a finding worth recording.
 *
 * ---------------------------------------------------------------------------
 * Expectations
 * ---------------------------------------------------------------------------
 *
 * Each symbol also carries an `expectation`, which is what makes this probe a
 * regression test rather than a report generator.  EXPECT_ABSENT rows are
 * negative controls: plausible-looking names that genuinely do not exist.
 * Without them a probe that returned "resolved" unconditionally -- a stubbed
 * dlsym, a handle that leaks the global symbol namespace -- would look like a
 * clean pass.
 *
 * Build (inside the Nix dev shell, no Xcode toolchain involved):
 *   clang -Wall -o probe macos_skylight_session_probe.c -framework CoreFoundation
 *
 * SkyLight itself is deliberately NOT linked: it is reached through dlopen, so
 * the built artifact records no link-time dependency on a private framework.
 */

#include <CoreFoundation/CoreFoundation.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *const kSkyLightPath =
    "/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
static const char *const kCoreGraphicsPath =
    "/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics";

typedef enum {
  CALL_NEVER = 0,
  CALL_READONLY = 1,
} disposition_t;

typedef enum {
  EXPECT_PRESENT = 0,
  EXPECT_ABSENT = 1,
} expectation_t;

typedef struct {
  const char *name;
  disposition_t disposition;
  expectation_t expectation;
  const char *note;
} probe_symbol_t;

/*
 * The candidate set.
 *
 * The three spellings M0.c names are here, plus the neighbours a create-based
 * design would need (release, the session-ID family, the audit-session family)
 * and the read-only queries.  The CGS* spellings are kept alongside the SLS*
 * ones on purpose: they are re-exports published by CoreGraphics, and showing
 * that both land on the same address is what establishes they are one function
 * under two names rather than two independent code paths to test.
 */
static const probe_symbol_t kSymbols[] = {
    /* --- session creation: the actual subject of M0.c --------------------- */
    {"SLSCreateLoginSession", CALL_NEVER, EXPECT_PRESENT,
     "modern spelling; creates a login session"},
    {"CGSCreateLoginSession", CALL_NEVER, EXPECT_PRESENT,
     "legacy spelling; CoreGraphics re-export of the above"},
    {"SLSCreateLoginSessionWithDataAndVisibility", CALL_NEVER, EXPECT_PRESENT,
     "login session with a payload and an initial visibility"},
    {"CGSCreateLoginSessionWithDataAndVisibility", CALL_NEVER, EXPECT_PRESENT,
     "legacy spelling of the payload+visibility form"},
    {"SLSCreateSession", CALL_NEVER, EXPECT_PRESENT, "non-login session constructor"},
    {"SLSCreateSessionWithDataAndOptions", CALL_NEVER, EXPECT_PRESENT,
     "session constructor taking an options bag"},
    {"SLSCreateSessionWithDataAndVisibility", CALL_NEVER, EXPECT_PRESENT,
     "session constructor taking an initial visibility"},
    {"SLSSessionCreateLoginSessionID", CALL_NEVER, EXPECT_PRESENT,
     "session-ID-returning variant of the login constructor"},
    {"SLSSessionCreateSessionIDWithOptions", CALL_NEVER, EXPECT_PRESENT,
     "session-ID-returning constructor with options"},
    {"SLSessionOwnerCreateNewSessionWithAuditSessionID", CALL_NEVER, EXPECT_PRESENT,
     "Obj-C-era owner object bound to an audit session"},
    {"SLSessionOwnerCreateBySettingLoginwindowConnection", CALL_NEVER, EXPECT_PRESENT,
     "owner object adopting an existing loginwindow connection"},

    /* --- session teardown: needed to clean up anything created ------------ */
    {"SLSReleaseSession", CALL_NEVER, EXPECT_PRESENT, "releases a session created above"},
    {"CGSReleaseSession", CALL_NEVER, EXPECT_PRESENT, "legacy spelling of the release entry point"},
    {"SLSSessionReleaseSessionID", CALL_NEVER, EXPECT_PRESENT,
     "releases a session by ID rather than by handle"},

    /* --- console/user switching: never called, presence is informative ----- */
    {"SLSSessionSwitchToSessionID", CALL_NEVER, EXPECT_PRESENT,
     "Fast User Switching by session ID; preempts the console"},
    {"SLSSessionSwitchToAuditSessionID", CALL_NEVER, EXPECT_PRESENT,
     "Fast User Switching by audit session ID"},
    {"SLSSwitchConsoleToSession", CALL_NEVER, EXPECT_PRESENT,
     "moves the physical console to another session"},

    /* --- audit-session correlation: the bridge to launchd's gui/<uid> ------ */
    {"SLSFindSessionAuditSessionID", CALL_NEVER, EXPECT_PRESENT,
     "maps a SkyLight session to its audit session ID"},
    {"SLSGetSessionUID", CALL_NEVER, EXPECT_PRESENT, "uid owning a session; takes a session id"},

    /* --- connection handle: resolving it is free, calling it connects ------ */
    {"SLSMainConnectionID", CALL_NEVER, EXPECT_PRESENT,
     "opens a WindowServer connection when called"},

    /* --- read-only enumeration and query: the only functions invoked ------ */
    {"SLSCopySessionList", CALL_READONLY, EXPECT_PRESENT, "enumerates existing sessions"},
    {"CGSCopySessionList", CALL_READONLY, EXPECT_PRESENT, "legacy spelling of the enumerator"},
    {"SLSCopyCurrentSessionDictionary", CALL_READONLY, EXPECT_PRESENT,
     "private backing of the public CGSessionCopyCurrentDictionary"},
    {"CGSCopyCurrentSessionDictionary", CALL_READONLY, EXPECT_PRESENT,
     "legacy spelling of the current-session query"},
    {"SLSSessionCopyAllSessionProperties", CALL_NEVER, EXPECT_PRESENT,
     "per-session property bag; takes a session id we do not have"},
    {"SLSSessionCopyCurrentSessionProperties", CALL_NEVER, EXPECT_PRESENT,
     "current-session property bag; argument shape unverified"},

    /* --- negative controls: plausible names that do NOT exist ------------- */
    {"SLSSetSessionVisibility", CALL_NEVER, EXPECT_ABSENT,
     "negative control: visibility is a constructor argument, not a setter"},
    {"CGSSetSessionVisibility", CALL_NEVER, EXPECT_ABSENT,
     "negative control: no legacy visibility setter either"},
    {"SLSSessionSwitchToSession", CALL_NEVER, EXPECT_ABSENT,
     "negative control: the real name carries the ID suffix"},
    {"SLSGetCurrentSession", CALL_NEVER, EXPECT_ABSENT,
     "negative control: no such getter; use the Copy* queries"},
};

static const size_t kSymbolCount = sizeof(kSymbols) / sizeof(kSymbols[0]);

/* A short, printable rendering of the leaf types a session dictionary holds. */
static void describe_cf(CFTypeRef value, char *out, size_t out_len) {
  if (value == NULL) {
    snprintf(out, out_len, "<null>");
    return;
  }
  CFTypeID type = CFGetTypeID(value);
  if (type == CFStringGetTypeID()) {
    if (!CFStringGetCString((CFStringRef)value, out, (CFIndex)out_len, kCFStringEncodingUTF8)) {
      snprintf(out, out_len, "<string:unprintable>");
    }
  } else if (type == CFNumberGetTypeID()) {
    long long number = 0;
    if (CFNumberGetValue((CFNumberRef)value, kCFNumberLongLongType, &number)) {
      snprintf(out, out_len, "%lld", number);
    } else {
      snprintf(out, out_len, "<number:unreadable>");
    }
  } else if (type == CFBooleanGetTypeID()) {
    snprintf(out, out_len, "%s", CFBooleanGetValue((CFBooleanRef)value) ? "true" : "false");
  } else {
    CFStringRef type_name = CFCopyTypeIDDescription(type);
    if (type_name == NULL ||
        !CFStringGetCString(type_name, out, (CFIndex)out_len, kCFStringEncodingUTF8)) {
      snprintf(out, out_len, "<type:%lu>", (unsigned long)type);
    }
    if (type_name != NULL) {
      CFRelease(type_name);
    }
  }
}

typedef struct {
  const char *prefix;
  long index;
} dict_dump_ctx_t;

static void dump_dict_entry(const void *key, const void *value, void *context) {
  dict_dump_ctx_t *ctx = (dict_dump_ctx_t *)context;
  char key_buf[256];
  char value_buf[512];
  describe_cf(key, key_buf, sizeof(key_buf));
  describe_cf(value, value_buf, sizeof(value_buf));
  printf("%s %ld %s = %s\n", ctx->prefix, ctx->index, key_buf, value_buf);
}

static void dump_dictionary(const char *prefix, long index, CFDictionaryRef dict) {
  printf("%s-KEYS %ld count=%ld\n", prefix, index, (long)CFDictionaryGetCount(dict));
  dict_dump_ctx_t ctx = {.prefix = prefix, .index = index};
  CFDictionaryApplyFunction(dict, dump_dict_entry, &ctx);
}

/*
 * Render whatever a read-only query returned.  The shape is not assumed: an
 * array of dictionaries and a bare dictionary are both handled, and anything
 * else is reported by type rather than dereferenced, because "this returns
 * something other than what the name suggests" is a result, not an error.
 */
static void dump_query_result(const char *symbol_name, CFTypeRef result) {
  if (result == NULL) {
    printf("QUERY %s RESULT null\n", symbol_name);
    return;
  }
  CFTypeID type = CFGetTypeID(result);

  if (type == CFArrayGetTypeID()) {
    CFArrayRef sessions = (CFArrayRef)result;
    CFIndex count = CFArrayGetCount(sessions);
    printf("QUERY %s RESULT array\n", symbol_name);
    printf("SESSION-COUNT %ld\n", (long)count);
    for (CFIndex i = 0; i < count; i++) {
      CFTypeRef entry = CFArrayGetValueAtIndex(sessions, i);
      if (entry != NULL && CFGetTypeID(entry) == CFDictionaryGetTypeID()) {
        dump_dictionary("SESSION", (long)i, (CFDictionaryRef)entry);
      } else {
        char entry_buf[128];
        describe_cf(entry, entry_buf, sizeof(entry_buf));
        printf("SESSION-KEYS %ld non-dictionary (%s)\n", (long)i, entry_buf);
      }
    }
  } else if (type == CFDictionaryGetTypeID()) {
    printf("QUERY %s RESULT dictionary\n", symbol_name);
    dump_dictionary("CURRENT-SESSION", 0, (CFDictionaryRef)result);
  } else {
    char type_buf[128];
    describe_cf(result, type_buf, sizeof(type_buf));
    printf("QUERY %s RESULT other (%s)\n", symbol_name, type_buf);
  }

  CFRelease(result);
}

/*
 * Call a read-only entry point in a forked child.  See the signature caveat in
 * the header comment: isolation turns a wrong prototype into a reported signal
 * instead of an aborted probe.
 */
static void call_readonly_in_child(const char *symbol_name, void *fn) {
  fflush(stdout);
  pid_t pid = fork();
  if (pid < 0) {
    printf("QUERY %s ERROR fork failed\n", symbol_name);
    return;
  }
  if (pid == 0) {
    typedef CFTypeRef (*copy_query_fn)(void);
    copy_query_fn query = (copy_query_fn)fn;
    dump_query_result(symbol_name, query());
    fflush(stdout);
    _exit(0);
  }

  int status = 0;
  if (waitpid(pid, &status, 0) < 0) {
    printf("QUERY %s ERROR waitpid failed\n", symbol_name);
    return;
  }
  if (WIFSIGNALED(status)) {
    printf("QUERY %s CRASHED signal=%d\n", symbol_name, WTERMSIG(status));
  } else if (WIFEXITED(status) && WEXITSTATUS(status) != 0) {
    printf("QUERY %s ERROR exit=%d\n", symbol_name, WEXITSTATUS(status));
  }
}

/*
 * The public CoreGraphics API for the same question, as ground truth: if the
 * private queries above and this one disagree about the current session, the
 * private ones are the suspect party.
 */
static void report_current_session_public_api(void) {
  void *cg = dlopen(kCoreGraphicsPath, RTLD_LAZY | RTLD_LOCAL);
  if (cg == NULL) {
    printf("PUBLIC-API CGSessionCopyCurrentDictionary UNAVAILABLE framework-not-loaded\n");
    return;
  }
  typedef CFDictionaryRef (*copy_current_fn)(void);
  copy_current_fn copy_current = (copy_current_fn)dlsym(cg, "CGSessionCopyCurrentDictionary");
  if (copy_current == NULL) {
    printf("PUBLIC-API CGSessionCopyCurrentDictionary MISSING\n");
    dlclose(cg);
    return;
  }
  printf("PUBLIC-API CGSessionCopyCurrentDictionary RESOLVED %p\n", (void *)copy_current);

  CFDictionaryRef current = copy_current();
  if (current == NULL) {
    printf("PUBLIC-CURRENT-SESSION none (no window server session for this process)\n");
    dlclose(cg);
    return;
  }
  dump_dictionary("PUBLIC-CURRENT-SESSION", 0, current);
  CFRelease(current);
  dlclose(cg);
}

static void report_host(void) {
  struct utsname host;
  if (uname(&host) == 0) {
    printf("HOST sysname=%s release=%s machine=%s\n", host.sysname, host.release, host.machine);
  } else {
    printf("HOST unknown\n");
  }
}

int main(int argc, char **argv) {
  bool enumerate = true;
  for (int i = 1; i < argc; i++) {
    if (strcmp(argv[i], "--symbols-only") == 0) {
      enumerate = false;
    } else if (strcmp(argv[i], "--enumerate") == 0) {
      enumerate = true;
    } else {
      fprintf(stderr, "usage: %s [--symbols-only|--enumerate]\n", argv[0]);
      return 2;
    }
  }

  printf("PROBE macos-skylight-session stage=A mode=read-only\n");
  report_host();

  void *skylight = dlopen(kSkyLightPath, RTLD_LAZY | RTLD_LOCAL);
  if (skylight == NULL) {
    const char *why = dlerror();
    printf("FRAMEWORK %s MISSING %s\n", kSkyLightPath, why != NULL ? why : "unknown");
    printf("PROBE-RESULT framework-unavailable\n");
    return 1;
  }
  printf("FRAMEWORK %s LOADED\n", kSkyLightPath);

  void *resolved[sizeof(kSymbols) / sizeof(kSymbols[0])];
  size_t resolved_count = 0;
  size_t mismatch_count = 0;
  for (size_t i = 0; i < kSymbolCount; i++) {
    resolved[i] = dlsym(skylight, kSymbols[i].name);
    const char *disposition =
        kSymbols[i].disposition == CALL_NEVER ? "NEVER-CALLED" : "CALLED-READONLY";
    const char *expectation =
        kSymbols[i].expectation == EXPECT_PRESENT ? "expect=present" : "expect=absent";
    bool present = resolved[i] != NULL;
    bool as_expected = present == (kSymbols[i].expectation == EXPECT_PRESENT);
    if (present) {
      resolved_count++;
      printf("SYMBOL %s RESOLVED %p %s %s -- %s\n", kSymbols[i].name, resolved[i], disposition,
             expectation, kSymbols[i].note);
    } else {
      printf("SYMBOL %s MISSING - %s %s -- %s\n", kSymbols[i].name, disposition, expectation,
             kSymbols[i].note);
    }
    if (!as_expected) {
      mismatch_count++;
      printf("SYMBOL-MISMATCH %s %s actual=%s\n", kSymbols[i].name, expectation,
             present ? "present" : "absent");
    }
  }
  printf("SYMBOL-SUMMARY resolved=%zu probed=%zu mismatched=%zu\n", resolved_count, kSymbolCount,
         mismatch_count);

  if (!enumerate) {
    printf("PROBE-RESULT symbols-only\n");
    dlclose(skylight);
    return mismatch_count == 0 ? 0 : 1;
  }

  for (size_t i = 0; i < kSymbolCount; i++) {
    if (kSymbols[i].disposition != CALL_READONLY || resolved[i] == NULL) {
      continue;
    }
    call_readonly_in_child(kSymbols[i].name, resolved[i]);
  }

  report_current_session_public_api();

  /*
   * Deliberate non-action, stated in the output so a reader of a captured log
   * cannot mistake "no create attempt" for "the create attempt was dropped by
   * accident".  See the SAFETY CONTRACT at the top of this file.
   */
  printf("CREATE-CALL NOT-ATTEMPTED reason=would-mutate-windowserver-state-on-a-live-host\n");
  printf("PROBE-RESULT %s\n", mismatch_count == 0 ? "ok" : "symbol-expectation-mismatch");
  dlclose(skylight);
  return mismatch_count == 0 ? 0 : 1;
}
