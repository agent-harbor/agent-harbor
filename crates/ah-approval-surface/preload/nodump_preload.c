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

#include <sys/prctl.h>
#include <unistd.h>

__attribute__((constructor)) static void ah_surface_nodump(void) {
  if (prctl(PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 ||
      prctl(PR_GET_DUMPABLE, 0, 0, 0, 0) != 0) {
    static const char message[] =
        "ah-surface-nodump: cannot make this process non-dumpable "
        "(APR-AREQ6); refusing to run\n";
    ssize_t ignored = write(2, message, sizeof message - 1);
    (void)ignored;
    _exit(125);
  }
}
