# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Probe for the argument-conditioned denials of the deny-risky seccomp filter
(sandbox_seccomp::build_deny_risky_seccomp_program), run with python3 under
the filter by deny_risky_filter_enforcement.rs and inside a sandbox by the
sandbox-core session e2e tests.

The raw system calls go through ctypes so the upper half of the 64-bit
argument register can be set (the CVE-2019-10063 bypass of a filter that
compares all 64 bits). Prints `<label>=ok` or `<label>=<errno name>` per call.

TIOCSTI targets the probe's own controlling terminal: a fresh pseudo-terminal
taken after setsid() in a forked child (the sandboxed process itself may lead
its process group). Unfiltered, that succeeds where dev.tty.legacy_tiocsti is
1 and fails with EIO where it is 0, never with the filter's EPERM.

Namespace creation goes through the raw clone(2) and clone3(2) system calls,
not unshare(1) (which uses unshare(2)): clone_newuser and clone3_newuser try
to create a nested user namespace (unfiltered, both succeed in a sandbox that
itself runs in an unprivileged user namespace; filtered, clone fails with
EPERM and clone3 with ENOSYS). clone_plain is a fork through raw clone. The
last lines check that ordinary process and thread creation still works under
the filter: glibc's pthread_create and posix_spawn try clone3 first and must
fall back to clone on ENOSYS. `git` is looked up on PATH and reported as
`git=missing` when absent.
"""
import ctypes, errno, fcntl, os, shutil, signal, socket, subprocess, sys, termios, threading
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
# PyDLL keeps the GIL across the call: the clone child continues in Python
# (only to _exit), and must not race another thread for the GIL there.
pylibc = ctypes.PyDLL(None, use_errno=True)
pylibc.syscall.restype = ctypes.c_long
NR_IOCTL, NR_SOCKET, NR_CLONE, NR_CLONE3 = {
    "x86_64": (16, 41, 56, 435),
    "aarch64": (29, 198, 220, 435),
}[os.uname().machine]
HIGH = 1 << 32
CLONE_NEWUSER = 0x10000000


class CloneArgs(ctypes.Structure):
    """struct clone_args, CLONE_ARGS_SIZE_VER0 (64 bytes)."""
    _fields_ = [(name, ctypes.c_uint64) for name in (
        "flags", "pidfd", "child_tid", "parent_tid", "exit_signal", "stack",
        "stack_size", "tls")]


def reap_clone(ret):
    """In the clone child (ret == 0), exit at once; in the parent, reap it."""
    if ret == 0:
        os._exit(0)
    if ret > 0:
        os.waitpid(ret, 0)
    return ret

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
    # clone(2)'s flags are its first argument on x86_64 and aarch64; the rest
    # (stack, parent_tid, child_tid/tls) are zero, i.e. fork semantics.
    for label, flags in (
        ("clone_newuser", CLONE_NEWUSER | signal.SIGCHLD),
        ("clone_plain", signal.SIGCHLD),
    ):
        ret = reap_clone(pylibc.syscall(ctypes.c_long(NR_CLONE), ctypes.c_ulong(flags),
                                        ctypes.c_long(0), ctypes.c_long(0),
                                        ctypes.c_long(0), ctypes.c_long(0)))
        print(f"{label}={outcome(ret)}", flush=True)
    args = CloneArgs(flags=CLONE_NEWUSER, exit_signal=signal.SIGCHLD)
    ret = reap_clone(pylibc.syscall(ctypes.c_long(NR_CLONE3), ctypes.byref(args),
                                    ctypes.c_size_t(ctypes.sizeof(args))))
    print(f"clone3_newuser={outcome(ret)}", flush=True)

    def attempt(label, action):
        try:
            action()
            print(f"{label}=ok", flush=True)
        except Exception as error:  # report, do not abort the remaining checks
            print(f"{label}={type(error).__name__}: {error}", flush=True)

    def start_thread():
        ran = []
        worker = threading.Thread(target=lambda: ran.append(True))
        worker.start()
        worker.join()
        if not ran:
            raise RuntimeError("thread did not run")

    def fork_child():
        child = os.fork()
        if child == 0:
            os._exit(7)
        if os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]) != 7:
            raise RuntimeError("forked child did not exit with 7")

    def spawn_child():
        child = os.posix_spawn(sys.executable, [sys.executable, "-c", "pass"], os.environ)
        if os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]) != 0:
            raise RuntimeError("posix_spawn child failed")

    def python_subprocess():
        subprocess.run([sys.executable, "-c", "print('x')"], check=True,
                       capture_output=True)

    attempt("thread", start_thread)
    attempt("fork", fork_child)
    attempt("posix_spawn", spawn_child)
    attempt("subprocess", python_subprocess)
    git = shutil.which("git")
    if git is None:
        print("git=missing", flush=True)
    else:
        attempt("git", lambda: subprocess.run([git, "--version"], check=True,
                                              capture_output=True))
    os._exit(0)
_, status = os.waitpid(pid, 0)
raise SystemExit(os.waitstatus_to_exitcode(status))
