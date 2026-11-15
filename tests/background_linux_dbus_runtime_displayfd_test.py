#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression test: the D-Bus runtime fixture reads Xvfb's whole `-displayfd` line.

The X server reports the display it picked with two writes to the descriptor,
the number and then a newline (xserver `os/connection.c`, `NotifyParentProcess`:
https://gitlab.freedesktop.org/xorg/xserver/-/blob/master/os/connection.c).
If the reader closes its end after the first write, the second fails and the
server exits with "Fatal server error: Cannot write display number to fd N",
which `tests/background_linux_dbus_runtime.py` then reported as "xvfb exited
with 1 while waiting for private D-Bus socket" (seen on home-pc, 2026-11-13).

Stand-in, justified: the writer is `/bin/sh` doing the server's two writes with
a pause between them, because a real Xvfb only loses the race under load, so it
cannot show the defect deterministically. The pipe, the descriptor passing and
the fixture's own reading function are real.

Run: python3 tests/background_linux_dbus_runtime_displayfd_test.py
"""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import background_linux_dbus_runtime as fixture  # noqa: E402


def main() -> int:
    read_fd, write_fd = os.pipe()
    try:
        # As the server does: the number, a pause, then the newline. A writer
        # whose second write fails (EPIPE) exits non-zero.
        writer = subprocess.Popen(
            ["/bin/sh", "-c", f'printf 7 >&{write_fd} && sleep 0.5 && printf "\\n" >&{write_fd}'],
            pass_fds=(write_fd,))
        os.close(write_fd)
        write_fd = -1
        number = fixture.read_display_number(read_fd, timeout=10)
    finally:
        os.close(read_fd)
        if write_fd >= 0:
            os.close(write_fd)
    status = writer.wait(timeout=10)
    if number != "7" or status != 0:
        print(f"FAILED: display number {number!r}, writer exit status {status} "
              "(non-zero: the reader closed the pipe before the server's newline)")
        return 1
    print("background_linux_dbus_runtime displayfd regression test passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
