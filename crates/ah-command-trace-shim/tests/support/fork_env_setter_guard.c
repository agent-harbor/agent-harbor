// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test-only tripwire for the C library's environment setters in the window
// between `fork` and `exec` (Linux, glibc).
//
// Preloaded in FRONT of the command-trace shim (`LD_PRELOAD=guard.so:shim.so`)
// by `tests/fork_exec_environment.rs`. It marks the child of a `fork()` made
// by a multithreaded process as "in the window" and, while it is, ends the
// process (exit status 97, one line on standard error) the moment anything in
// it calls `setenv`, `unsetenv`, `putenv` or `clearenv`.
//
// Why those four: glibc guards them with a private lock (`envlock` in
// stdlib/setenv.c) that `fork` does not reset in the child. When another
// thread of the parent is inside one of them at the fork, the child's copy of
// the lock is held by a thread the child does not have, and the child's own
// call waits for ever. `getenv` takes no lock, so the tripwire leaves it
// alone, and the allocator too: glibc's `fork` takes every malloc arena
// lock and resets them in the child, so the shim may allocate there. See
// fork(2), "the child can safely execute only async-signal-safe operations
// until such time as it calls execve(2)"
// (https://man7.org/linux/man-pages/man2/fork.2.html), and signal-safety(7),
// which lists none of the four
// (https://man7.org/linux/man-pages/man7/signal-safety.7.html).
//
// Why a tripwire instead of a stress test: a race that happens not to hit
// proves nothing, while any call into these functions from the window is the
// defect whether or not another thread held the lock this time. The shim
// reaches them through the dynamic symbol table (Rust's `std::env` calls the C
// library's `setenv`/`unsetenv`, and so would a direct `libc::unsetenv`), so a
// definition earlier in the preload list sees every such call.
//
// It does not trust the shim to say when the window is open: it interposes
// `fork()` itself and decides from `/proc/self/task` (whose link count is two
// plus the number of threads) whether the forking process was multithreaded.
// The window opens in the child before the atfork child handlers other code
// registered later run (the C library runs child handlers inside `fork()`, in
// registration order, and this library registers its own from its
// constructor), so the shim's own `fork` hook is inside it too, and closes
// when `execve` replaces the process image.
//
// Arming: only when `AH_FORK_WINDOW_GUARD=1` is in the environment at load.
// Output goes through the raw `write` system call so that the shim's own
// `write` hook is not entered from inside a tripwire.

#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

/// The exit status of a process the tripwire ended.
#define GUARD_EXIT_STATUS 97

static int armed;
static volatile int in_window;
// Set by `fork()` in the parent for the duration of the call: whether the
// child it is making will be in the window. The child's copy is what the
// atfork child handler reads.
static volatile int forking_into_window;

static pid_t (*next_fork)(void);
static int (*next_setenv)(const char *, const char *, int);
static int (*next_unsetenv)(const char *);
static int (*next_putenv)(char *);
static int (*next_clearenv)(void);

static void raw_write(const char *text) {
  size_t length = strlen(text);
  while (length > 0) {
    long written = syscall(SYS_write, 2, text, length);
    if (written <= 0) {
      return;
    }
    text += written;
    length -= (size_t)written;
  }
}

static void trip(const char *what) {
  if (!armed || !in_window) {
    return;
  }
  raw_write("[fork-env-setter-guard] ");
  raw_write(what);
  raw_write(" called in the child of a multithreaded fork before exec\n");
  syscall(SYS_exit_group, GUARD_EXIT_STATUS);
}

// The next definitions are resolved on first use, not in a constructor: the
// libraries preloaded after this one (the shim) are initialised first, and
// their constructors already call some of these functions. A first use inside
// the window trips before it resolves anything.
#define NEXT(name)                                                                                 \
  ({                                                                                               \
    if (next_##name == NULL) {                                                                     \
      next_##name = (__typeof__(next_##name))dlsym(RTLD_NEXT, #name);                              \
    }                                                                                              \
    next_##name;                                                                                   \
  })

// The first atfork child handler: it opens the window before any handler
// registered after it runs.
static void open_window_in_child(void) {
  if (forking_into_window) {
    in_window = 1;
  }
}

__attribute__((constructor)) static void guard_init(void) {
  const char *arm = getenv("AH_FORK_WINDOW_GUARD");
  armed = arm != NULL && arm[0] == '1' && arm[1] == '\0';
  if (armed) {
    pthread_atfork(NULL, NULL, open_window_in_child);
  }
}

/// Whether the calling process has more than one thread (`/proc/self/task`
/// has `2 + threads` links). Unknown counts as multithreaded.
static int process_is_multithreaded(void) {
  struct stat st;
  if (stat("/proc/self/task", &st) != 0) {
    return 1;
  }
  return st.st_nlink > 3;
}

pid_t fork(void) {
  forking_into_window = process_is_multithreaded();
  pid_t pid = NEXT(fork)();
  // In the child the window is open already (`open_window_in_child`).
  if (pid != 0) {
    forking_into_window = 0;
  }
  return pid;
}

int setenv(const char *name, const char *value, int overwrite) {
  trip("setenv");
  return NEXT(setenv)(name, value, overwrite);
}

int unsetenv(const char *name) {
  trip("unsetenv");
  return NEXT(unsetenv)(name);
}

int putenv(char *entry) {
  trip("putenv");
  return NEXT(putenv)(entry);
}

int clearenv(void) {
  trip("clearenv");
  return NEXT(clearenv)();
}
