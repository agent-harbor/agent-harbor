#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run a command attached to a pseudo-terminal of a fixed size, passing
# argv through verbatim (no shell re-parsing — avoids the quoting and
# $SHELL ambiguities of util-linux `script -c "<string>"`). `ah <agent>`
# drives a TUI that requires a real TTY; a 0x0 winsize panics its vt100
# grid, so we set the size on the slave *before* exec to avoid a race.
#
# Usage: ptyrun.py <cmd> [args...]     # child output is drained/discarded
import os
import sys
import fcntl
import termios
import struct
import select


def main() -> int:
    argv = sys.argv[1:]
    if not argv:
        sys.stderr.write("usage: ptyrun.py CMD [ARGS...]\n")
        return 2

    master, slave = os.openpty()
    # Fixed, non-zero window size on the side the child will use.
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))

    pid = os.fork()
    if pid == 0:
        # Child: new session, slave becomes the controlling TTY + stdio.
        os.setsid()
        try:
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
        except OSError:
            pass
        os.dup2(slave, 0)
        os.dup2(slave, 1)
        os.dup2(slave, 2)
        if slave > 2:
            os.close(slave)
        os.close(master)
        try:
            os.execvp(argv[0], argv)
        except OSError as e:
            sys.stderr.write(f"ptyrun: exec {argv[0]}: {e}\n")
            os._exit(127)

    # Parent: drain the master so the child never blocks on a full pty.
    # If PTYRUN_LOG is set, tee the child's output there (debugging).
    os.close(slave)
    logfd = None
    logpath = os.environ.get("PTYRUN_LOG")
    if logpath:
        try:
            logfd = os.open(logpath, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
        except OSError:
            logfd = None
    while True:
        try:
            r, _, _ = select.select([master], [], [], 1.0)
            if master in r:
                data = os.read(master, 4096)
                if not data:
                    break
                if logfd is not None:
                    os.write(logfd, data)
        except OSError:
            break
    if logfd is not None:
        os.close(logfd)
    _, status = os.waitpid(pid, 0)
    if os.WIFEXITED(status):
        return os.WEXITSTATUS(status)
    if os.WIFSIGNALED(status):
        return 128 + os.WTERMSIG(status)
    return 1


if __name__ == "__main__":
    sys.exit(main())
