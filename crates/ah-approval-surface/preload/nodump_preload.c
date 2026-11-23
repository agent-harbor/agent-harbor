// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// The approval surface browser's non-dumpable constructor (APR-AREQ6 of
// specs/Interactive-Login-Requests.md, milestone AQ10).
//
// `execve(2)` makes a process dumpable again, so the server that starts the
// surface browser cannot make it non-dumpable from outside: it has to happen
// inside the new image. This object is preloaded into the browser (and into
// any wrapper script's interpreter on the way, which execs the browser with
// the same environment) through `LD_PRELOAD`, and its constructor runs before
// the browser's `main`. A non-dumpable process's `/proc/<pid>` entries
// (`fd/`, `environ`, `mem`, `maps`, `exe`) are owned by root and refused to
// other processes of the same user, and `ptrace(2)` attach is refused too
// (https://man7.org/linux/man-pages/man2/pr_set_dumpable.2const.html,
// https://man7.org/linux/man-pages/man5/proc_pid.5.html).
//
// It fails closed: a process this object is loaded into that cannot be made
// non-dumpable exits rather than run as a surface browser others can inspect.
//
// It uses no C library. Every call is a raw system call, so the object has no
// `DT_NEEDED` entry and no undefined symbol (`build.rs` links it with
// `-nostdlib`). Any toolchain the crate is built with can therefore link it,
// including the fully static musl one of the release CLI, which cannot link a
// libc-using shared object; and it loads into the browser whatever C library
// the browser uses (a glibc Chromium beside a musl-built `ah`). Only kernel
// UAPI headers are included, for constants.

#include <asm/unistd.h>   // __NR_prctl, __NR_write, __NR_exit_group
#include <linux/prctl.h>  // PR_SET_DUMPABLE, PR_GET_DUMPABLE

// A raw Linux system call with up to three arguments. It returns what the
// kernel returns: the result, or -errno.
//
// The register conventions are the kernel's (syscall(2), "Architecture calling
// conventions": https://man7.org/linux/man-pages/man2/syscall.2.html).
// "memory" is clobbered because `write` reads the buffer it is handed.
#if defined(__x86_64__)
static long ah_syscall3(long number, long a, long b, long c) {
  long result;
  // `syscall` clobbers rcx (the return address) and r11 (rflags).
  __asm__ volatile("syscall"
                   : "=a"(result)
                   : "a"(number), "D"(a), "S"(b), "d"(c)
                   : "rcx", "r11", "memory");
  return result;
}
#elif defined(__aarch64__)
static long ah_syscall3(long number, long a, long b, long c) {
  register long x8 __asm__("x8") = number;
  register long x0 __asm__("x0") = a;
  register long x1 __asm__("x1") = b;
  register long x2 __asm__("x2") = c;
  __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
  return x0;
}
#else
#error "nodump_preload.c: add the raw system call convention of this architecture"
#endif

__attribute__((constructor)) static void ah_surface_nodump(void) {
  // prctl(2)'s unused arguments are ignored for these two options
  // (https://man7.org/linux/man-pages/man2/prctl.2.html).
  if (ah_syscall3(__NR_prctl, PR_SET_DUMPABLE, 0, 0) != 0 ||
      ah_syscall3(__NR_prctl, PR_GET_DUMPABLE, 0, 0) != 0) {
    static const char message[] =
        "ah-surface-nodump: cannot make this process non-dumpable "
        "(APR-AREQ6); refusing to run\n";
    // Best effort, as before: the exit status is what tells.
    (void)ah_syscall3(__NR_write, 2, (long)message, sizeof message - 1);
    // exit_group, not exit: every thread of the process ends, as with _exit(2).
    for (;;) {
      (void)ah_syscall3(__NR_exit_group, 125, 0, 0);
    }
  }
}
