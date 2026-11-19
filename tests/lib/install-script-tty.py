#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run a command on a fresh pseudo-terminal and answer its [y/N] prompts.

Usage: install-script-tty.py ANSWERS TIMEOUT -- COMMAND [ARGS...]

ANSWERS is a comma-separated list ("n", "y,y"); each prompt the command prints
(text ending in "[y/N] " or "[Y/n] ") gets the next answer and a newline. A
prompt beyond the list is answered with an empty line (the prompt's default).
The command's terminal output goes to stdout, and the exit status is the
command's own (128 + signal when a signal ended it, 124 on TIMEOUT seconds).

The install script's tests (tests/install-script-*-test) run the installer
without a controlling terminal (setsid), which covers "no terminal". The
interactive answers need a real terminal: the installer reads them from
/dev/tty, which only a controlling terminal provides, so this gives the
command one, as a user's shell would (pty(7),
https://docs.python.org/3/library/pty.html). Every wait is bounded by TIMEOUT.
pty.fork() makes the child the leader of a new session and process group, so
on a timeout that group (the child and anything it started, and nothing else)
is killed, and the child is reaped.
"""

from __future__ import annotations

import os
import pty
import select
import signal
import sys
import time

PROMPTS = (b"[y/N] ", b"[Y/n] ")


def timed_out(pid: int, fd: int, transcript: bytearray, timeout: float) -> int:
    """Kill the child's own process group (pgid == pid, see the docstring), reap the child."""
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    os.waitpid(pid, 0)  # SIGKILL cannot be caught: this returns promptly
    os.close(fd)
    sys.stdout.buffer.write(bytes(transcript))
    sys.stdout.write(f"\n[install-script-tty: timed out after {timeout}s]\n")
    return 124


def main(argv: list[str]) -> int:
    if len(argv) < 4 or argv[2] != "--":
        sys.stderr.write(__doc__ or "")
        return 2
    answers = [a for a in argv[0].split(",") if a != ""] if argv[0] else []
    timeout = float(argv[1])
    command = argv[3:]

    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.execvp(command[0], command)
        finally:
            os._exit(127)

    transcript = bytearray()
    pending = bytearray()  # output since the last answer, searched for a prompt
    deadline = time.monotonic() + timeout
    status = None
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return timed_out(pid, fd, transcript, timeout)
        ready, _, _ = select.select([fd], [], [], min(remaining, 0.2))
        if ready:
            try:
                chunk = os.read(fd, 4096)
            except OSError:  # EIO: the child closed the terminal
                chunk = b""
            if not chunk:
                break
            transcript += chunk
            pending += chunk
            if any(pending.endswith(p) for p in PROMPTS):
                answer = answers.pop(0) if answers else ""
                os.write(fd, answer.encode() + b"\n")
                pending.clear()
        else:
            done, st = os.waitpid(pid, os.WNOHANG)
            if done:
                status = st
                # Drain what is left on the terminal.
                try:
                    while time.monotonic() < deadline and select.select([fd], [], [], 0.1)[0]:
                        chunk = os.read(fd, 4096)
                        if not chunk:
                            break
                        transcript += chunk
                except OSError:
                    pass
                break
    # The terminal closed (EOF or EIO) before the child was seen to exit: wait
    # for it, but no longer than the deadline.
    while status is None:
        done, st = os.waitpid(pid, os.WNOHANG)
        if done:
            status = st
        elif time.monotonic() >= deadline:
            return timed_out(pid, fd, transcript, timeout)
        else:
            time.sleep(0.05)
    os.close(fd)
    sys.stdout.buffer.write(bytes(transcript))
    if os.WIFSIGNALED(status):
        return 128 + os.WTERMSIG(status)
    return os.WEXITSTATUS(status)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
