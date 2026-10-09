# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Probe for the argument-conditioned denials of the deny-risky seccomp filter
(sandbox_seccomp::build_bwrap_seccomp_program), run with python3 inside a
sandbox by the sandbox-core session and bubblewrap provider e2e tests.

The raw system calls go through ctypes so the upper half of the 64-bit
argument register can be set (the CVE-2019-10063 bypass of a filter that
compares all 64 bits). Prints `<label>=ok` or `<label>=<errno name>` per call.

TIOCSTI targets the probe's own controlling terminal: a fresh pseudo-terminal
taken after setsid() in a forked child (the sandboxed process itself may lead
its process group). Unfiltered, that succeeds where dev.tty.legacy_tiocsti is
1 and fails with EIO where it is 0, never with the filter's EPERM.
"""
import ctypes, errno, fcntl, os, socket, termios
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
NR_IOCTL, NR_SOCKET = {"x86_64": (16, 41), "aarch64": (29, 198)}[os.uname().machine]
HIGH = 1 << 32

def outcome(ret):
    if ret >= 0:
        return "ok"
    err = ctypes.get_errno()
    return errno.errorcode.get(err, str(err))

pid = os.fork()
if pid == 0:
    os.setsid()
    master, slave = os.openpty()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    byte = ctypes.c_char(b"x")
    for label, request in (
        ("tiocsti", termios.TIOCSTI),
        ("tiocsti_high", termios.TIOCSTI | HIGH),
        ("tioclinux", termios.TIOCLINUX),
    ):
        ret = libc.syscall(ctypes.c_long(NR_IOCTL), ctypes.c_long(slave),
                           ctypes.c_ulong(request), ctypes.byref(byte))
        print(f"{label}={outcome(ret)}", flush=True)
    for label, family in (
        ("vsock", socket.AF_VSOCK),
        ("vsock_high", socket.AF_VSOCK | HIGH),
        ("unix", socket.AF_UNIX),
        ("inet", socket.AF_INET),
    ):
        ret = libc.syscall(ctypes.c_long(NR_SOCKET), ctypes.c_ulong(family),
                           ctypes.c_long(socket.SOCK_STREAM), ctypes.c_long(0))
        print(f"{label}={outcome(ret)}", flush=True)
    os._exit(0)
_, status = os.waitpid(pid, 0)
raise SystemExit(os.waitstatus_to_exitcode(status))
