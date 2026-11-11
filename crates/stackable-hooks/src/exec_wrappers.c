// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The C library's exec and spawn wrappers that reach the kernel through its
// own internal symbols, re-implemented over the hooked entry points.
//
// Spec: specs/Command-Execution-Tracing.md § 8 "Propagation Cannot Be
// Escaped". glibc spells execl/execle/execlp, system, popen and wordexp in
// terms of __execve / __posix_spawn, which no LD_PRELOAD interposition sees
// (measured on glibc 2.42: execl("/bin/sh", ...) execs with the caller's
// environment untouched). Each function here does what the C library
// documents, but starts its child through execv / execve / execvp /
// posix_spawn — the exported, hooked symbols — so every hook in the chain
// (the exec-time veto, tracing, the environment rebuild) applies.
//
// This file is C because the exec-l functions are variadic, which stable
// Rust cannot define, and because popen/pclose are about FILE streams. It is
// compiled for glibc targets only (build.rs). Its functions are hidden: a
// Rust cdylib exports only the symbols Rust defines, so the exported names
// (`execl`, `system`, ...) are naked tail-jump trampolines in
// `exec_trampolines.rs`, which reach these with the caller's registers and
// stack untouched — variadic arguments included.

#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
#include <wordexp.h>

extern char **environ;

#define SHELL_PATH "/bin/sh"
#define SHELL_NAME "sh"

// ── exec-l: collect the variadic list, then the matching exec-v ──────────
//
// https://man7.org/linux/man-pages/man3/exec.3.html: "The list of arguments
// must be terminated by a null pointer". The vector is built on the stack,
// as glibc's own implementation does, so nothing is allocated.

static size_t count_args(const char *arg, va_list ap) {
  size_t count = 1;
  if (arg == NULL) {
    return 0;
  }
  while (va_arg(ap, const char *) != NULL) {
    count++;
  }
  return count;
}

__attribute__((visibility("hidden"))) int stackable_hooks_execl(const char *path, const char *arg, ...) {
  va_list ap;
  va_start(ap, arg);
  size_t argc = count_args(arg, ap);
  va_end(ap);

  char *argv[argc + 1];
  va_start(ap, arg);
  if (argc > 0) {
    argv[0] = (char *)arg;
    for (size_t i = 1; i < argc; i++) {
      argv[i] = va_arg(ap, char *);
    }
  }
  argv[argc] = NULL;
  va_end(ap);
  return execv(path, argv);
}

__attribute__((visibility("hidden"))) int stackable_hooks_execlp(const char *file, const char *arg, ...) {
  va_list ap;
  va_start(ap, arg);
  size_t argc = count_args(arg, ap);
  va_end(ap);

  char *argv[argc + 1];
  va_start(ap, arg);
  if (argc > 0) {
    argv[0] = (char *)arg;
    for (size_t i = 1; i < argc; i++) {
      argv[i] = va_arg(ap, char *);
    }
  }
  argv[argc] = NULL;
  va_end(ap);
  return execvp(file, argv);
}

// execle: the environment follows the terminating NULL.
__attribute__((visibility("hidden"))) int stackable_hooks_execle(const char *path, const char *arg, ...) {
  va_list ap;
  va_start(ap, arg);
  size_t argc = count_args(arg, ap);
  va_end(ap);

  char *argv[argc + 1];
  char *const *envp;
  va_start(ap, arg);
  if (argc > 0) {
    argv[0] = (char *)arg;
    for (size_t i = 1; i < argc; i++) {
      argv[i] = va_arg(ap, char *);
    }
    (void)va_arg(ap, char *); // the terminating NULL
  }
  argv[argc] = NULL;
  envp = va_arg(ap, char *const *);
  va_end(ap);
  return execve(path, argv, envp);
}

// ── system ───────────────────────────────────────────────────────────────
//
// https://pubs.opengroup.org/onlinepubs/9799919799/functions/system.html and
// https://man7.org/linux/man-pages/man3/system.3.html: SIGCHLD blocked and
// SIGINT/SIGQUIT ignored in the caller while the command runs, both restored
// to their defaults (and the caller's mask) in the child; a NULL command
// asks whether a shell is available; a shell that cannot be started is
// reported as if it had exited 127. The shell is run as `sh -c -- command`,
// as glibc 2.42 does (measured: a command starting with `-` is run, not read
// as an option).
//
// Several threads may be in system() at once: as glibc's sysdeps/posix/
// system.c does, the first one in saves and ignores SIGINT/SIGQUIT and the
// last one out restores them, under a lock, so one thread's return cannot
// restore the handlers while another's command still runs.

static pthread_mutex_t system_lock = PTHREAD_MUTEX_INITIALIZER;
static int system_users = 0;
static struct sigaction system_saved_int, system_saved_quit;

__attribute__((visibility("hidden"))) int stackable_hooks_system(const char *command) {
  if (command == NULL) {
    return access(SHELL_PATH, X_OK) == 0;
  }

  struct sigaction ignore;
  sigset_t child_mask, saved_mask;
  memset(&ignore, 0, sizeof ignore);
  ignore.sa_handler = SIG_IGN;
  sigemptyset(&ignore.sa_mask);

  pthread_mutex_lock(&system_lock);
  if (system_users++ == 0) {
    sigaction(SIGINT, &ignore, &system_saved_int);
    sigaction(SIGQUIT, &ignore, &system_saved_quit);
  }
  sigset_t defaults;
  sigemptyset(&defaults);
  if (system_saved_int.sa_handler != SIG_IGN) {
    sigaddset(&defaults, SIGINT);
  }
  if (system_saved_quit.sa_handler != SIG_IGN) {
    sigaddset(&defaults, SIGQUIT);
  }
  pthread_mutex_unlock(&system_lock);

  sigemptyset(&child_mask);
  sigaddset(&child_mask, SIGCHLD);
  sigprocmask(SIG_BLOCK, &child_mask, &saved_mask);

  posix_spawnattr_t attr;
  posix_spawnattr_init(&attr);
  posix_spawnattr_setsigmask(&attr, &saved_mask);
  posix_spawnattr_setsigdefault(&attr, &defaults);
  posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK);

  char *argv[] = {SHELL_NAME, "-c", "--", (char *)command, NULL};
  pid_t pid;
  int status;
  int rc = posix_spawn(&pid, SHELL_PATH, NULL, &attr, argv, environ);
  posix_spawnattr_destroy(&attr);
  if (rc == 0) {
    while (waitpid(pid, &status, 0) < 0) {
      if (errno != EINTR) {
        status = -1;
        break;
      }
    }
  } else {
    status = 127 << 8; // W_EXITCODE(127, 0), as glibc reports it
  }

  int saved_errno = errno;
  pthread_mutex_lock(&system_lock);
  if (--system_users == 0) {
    sigaction(SIGINT, &system_saved_int, NULL);
    sigaction(SIGQUIT, &system_saved_quit, NULL);
  }
  pthread_mutex_unlock(&system_lock);
  sigprocmask(SIG_SETMASK, &saved_mask, NULL);
  errno = saved_errno;
  return status;
}

// ── popen / pclose ───────────────────────────────────────────────────────
//
// https://pubs.opengroup.org/onlinepubs/9799919799/functions/popen.html and
// https://man7.org/linux/man-pages/man3/popen.3.html: mode "r" or "w",
// optionally with "e" (close-on-exec on the caller's end); the child closes
// the streams of every earlier popen still open; pclose waits for the child
// and returns its status.

struct popen_child {
  FILE *stream;
  int fd;
  pid_t pid;
  struct popen_child *next;
};

static struct popen_child *popen_children = NULL;
static pthread_mutex_t popen_lock = PTHREAD_MUTEX_INITIALIZER;

__attribute__((visibility("hidden"))) FILE *stackable_hooks_popen(const char *command, const char *mode) {
  if (mode == NULL || (mode[0] != 'r' && mode[0] != 'w')) {
    errno = EINVAL;
    return NULL;
  }
  int reading = mode[0] == 'r';
  int cloexec = strchr(mode + 1, 'e') != NULL;

  int fds[2];
  if (pipe2(fds, O_CLOEXEC) != 0) {
    return NULL;
  }
  int parent_end = reading ? fds[0] : fds[1];
  int child_end = reading ? fds[1] : fds[0];
  int child_target = reading ? STDOUT_FILENO : STDIN_FILENO;

  struct popen_child *entry = malloc(sizeof *entry);
  if (entry == NULL) {
    close(fds[0]);
    close(fds[1]);
    errno = ENOMEM;
    return NULL;
  }

  posix_spawn_file_actions_t actions;
  posix_spawn_file_actions_init(&actions);
  // dup2 clears close-on-exec on the target; when the pipe end already is
  // the target descriptor, dup2 would be a no-op, so clear it by hand.
  if (child_end == child_target) {
    // Not reachable with pipe2 on fds 0/1 unless the caller closed its
    // standard streams; handled by duplicating out of the way first.
    int moved = fcntl(child_end, F_DUPFD_CLOEXEC, 3);
    close(child_end);
    child_end = moved;
  }
  posix_spawn_file_actions_adddup2(&actions, child_end, child_target);

  pthread_mutex_lock(&popen_lock);
  for (struct popen_child *other = popen_children; other != NULL; other = other->next) {
    // An earlier stream on the child's own standard descriptor is already
    // replaced by the dup2 above; closing it would close the child's pipe.
    if (other->fd != child_target) {
      posix_spawn_file_actions_addclose(&actions, other->fd);
    }
  }

  char *argv[] = {SHELL_NAME, "-c", "--", (char *)command, NULL};
  pid_t pid;
  int rc = posix_spawn(&pid, SHELL_PATH, &actions, NULL, argv, environ);
  posix_spawn_file_actions_destroy(&actions);
  close(child_end);
  if (rc != 0) {
    pthread_mutex_unlock(&popen_lock);
    close(parent_end);
    free(entry);
    errno = rc;
    return NULL;
  }
  if (!cloexec) {
    fcntl(parent_end, F_SETFD, 0);
  }
  FILE *stream = fdopen(parent_end, reading ? "r" : "w");
  if (stream == NULL) {
    int saved = errno;
    pthread_mutex_unlock(&popen_lock);
    close(parent_end);
    waitpid(pid, NULL, 0);
    free(entry);
    errno = saved;
    return NULL;
  }
  entry->stream = stream;
  entry->fd = parent_end;
  entry->pid = pid;
  entry->next = popen_children;
  popen_children = entry;
  pthread_mutex_unlock(&popen_lock);
  return stream;
}

__attribute__((visibility("hidden"))) int stackable_hooks_pclose(FILE *stream) {
  pthread_mutex_lock(&popen_lock);
  struct popen_child **link = &popen_children;
  while (*link != NULL && (*link)->stream != stream) {
    link = &(*link)->next;
  }
  struct popen_child *entry = *link;
  if (entry != NULL) {
    *link = entry->next;
  }
  pthread_mutex_unlock(&popen_lock);

  if (entry == NULL) {
    // Not a stream this file opened (one opened before this library was
    // loaded, say): the C library's own pclose owns it.
    int (*real_pclose)(FILE *) = (int (*)(FILE *))dlsym(RTLD_NEXT, "pclose");
    if (real_pclose == NULL) {
      errno = ECHILD;
      return -1;
    }
    return real_pclose(stream);
  }

  pid_t pid = entry->pid;
  free(entry);
  fclose(stream);
  int status;
  while (waitpid(pid, &status, 0) < 0) {
    if (errno != EINTR) {
      return -1;
    }
  }
  return status;
}

// ── wordexp ──────────────────────────────────────────────────────────────
//
// https://man7.org/linux/man-pages/man3/wordexp.3.html: command substitution
// runs the shell through glibc's internal exec with the process environment.
// Word expansion is far too much to re-implement, so the environment is what
// changes: before a call that may substitute commands (no WRDE_NOCMD), the
// Rust side writes the session's latched configuration into the process
// environment with setenv/unsetenv (`apply_child_environment` in
// propagation_hooks.rs), and it stays there. `environ` itself is never
// swapped: the C library may reallocate the array it owns while the call
// runs, and pointers another thread got from getenv must stay valid.

typedef int (*apply_environ_fn)(void);

static apply_environ_fn apply_environ_cb = NULL;

// Called by the Rust side of this library from its constructor. Hidden, so
// each library that links stackable-hooks reaches its own copy.
__attribute__((visibility("hidden"))) void stackable_hooks_set_environ_callback(apply_environ_fn apply) {
  apply_environ_cb = apply;
}

__attribute__((visibility("hidden"))) int stackable_hooks_wordexp(const char *words, wordexp_t *pwordexp, int flags) {
  int (*real_wordexp)(const char *, wordexp_t *, int) =
      (int (*)(const char *, wordexp_t *, int))dlsym(RTLD_NEXT, "wordexp");
  if (real_wordexp == NULL) {
    return WRDE_NOSPACE;
  }
  if (!(flags & WRDE_NOCMD) && apply_environ_cb != NULL && apply_environ_cb() != 0) {
    // An armed process whose child environment cannot be built: no command
    // substitution may run without the session's configuration.
    return WRDE_NOSPACE;
  }
  return real_wordexp(words, pwordexp, flags);
}
