# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Probe for the terminal rules every Linux sandbox launch installs
(sandbox_seccomp::build_terminal_injection_seccomp_program and the two
programs that hold the same rules), run with python3 under each program by
deny_risky_filter_enforcement.rs, unfiltered as their control, and inside a
sandbox on each launch path by the sandbox-core and ah-cli tests.

Prints `<label>=ok`, `<label>=<errno name>` or `<label>=killed-<signal>` per
call, and `<label>=not-proven-here` for a call this machine cannot make.

The probe never touches the terminal it was started from: a forked child
calls setsid(), opens a pseudo-terminal of its own and makes it its
controlling terminal (TIOCSCTTY), the terminal TIOCSTI may target. Its
calls, then the same calls from a grandchild it forks (`child_` labels):

- tiocsti, tioclinux: the two requests the filter refuses with EPERM;
- tiocsti_high, tioclinux_high: the same with the upper half of the 64-bit
  request register set, which the kernel ignores (an `unsigned int cmd`);
- winsize: TIOCGWINSZ, an ordinary terminal call that must keep working;
- i386_getpid, i386_tiocsti, i386_tioclinux (x86_64 only): an ordinary call
  and the two requests through the i386 entry point (`int 0x80`);
- x32_getpid, x32_tiocsti, x32_tioclinux (x86_64 only): the same through the
  x32 system call numbers (ENOSYS from a kernel without the x32 ABI);
- each 32-bit call in a process of its own, since a filter that does not hold
  its architecture kills it (libseccomp's default bad-architecture action).
  On an aarch64 machine the 32-bit ARM calls are `not-proven-here`.

Unfiltered, no call answers EPERM: TIOCSTI succeeds where
dev.tty.legacy_tiocsti is 1 (the i386 call passes a NULL byte pointer and
gets EFAULT) and fails with EIO where it is 0; TIOCLINUX on a pseudo-terminal
fails with ENOTTY. So EPERM is the filter's answer, never the kernel's.
"""
import ctypes, errno, fcntl, mmap, os, signal, struct, termios

libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
MACHINE = os.uname().machine
NR_IOCTL = {"x86_64": 16, "aarch64": 29}[MACHINE]
HIGH = 1 << 32
I386_NR_GETPID, I386_NR_IOCTL = 20, 54
X32_BIT, X32_NR_GETPID, X32_NR_IOCTL = 0x40000000, 39, 514


def i386_code(number):
    """x86_64 code for `int f(int a, unsigned b)`: the i386 system call
    `number`(a, b, NULL) through `int 0x80`, returning -errno or the result.
    push rbx; mov eax, number; mov ebx, edi; mov ecx, esi; xor edx, edx;
    int 0x80; pop rbx; ret"""
    return bytes([
        0x53, 0xB8, number, 0x00, 0x00, 0x00, 0x89, 0xFB, 0x89, 0xF1,
        0x31, 0xD2, 0xCD, 0x80, 0x5B, 0xC3,
    ])


def errno_name(err):
    return errno.errorcode.get(err, str(err))


def outcome(ret):
    if ret >= 0:
        return "ok"
    return errno_name(ctypes.get_errno())


def ioctl64(fd, request, argument):
    return outcome(libc.syscall(ctypes.c_long(NR_IOCTL), ctypes.c_long(fd),
                                ctypes.c_ulong(request), argument))


def in_own_process(call):
    """Run `call` (returns an outcome string) in a forked process; report how
    that process ended if it did not report itself."""
    read_end, write_end = os.pipe()
    pid = os.fork()
    if pid == 0:
        os.close(read_end)
        os.write(write_end, call().encode())
        os._exit(0)
    os.close(write_end)
    reported = os.read(read_end, 256).decode()
    os.close(read_end)
    _, status = os.waitpid(pid, 0)
    if os.WIFSIGNALED(status):
        return "killed-" + signal.Signals(os.WTERMSIG(status)).name
    return reported or "no-report"


def i386_call(number, a=0, b=0):
    page = mmap.mmap(-1, mmap.PAGESIZE,
                     prot=mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC)
    page.write(i386_code(number))
    address = ctypes.addressof(ctypes.c_char.from_buffer(page))
    function = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_int, ctypes.c_uint)(address)
    ret = function(a, b)
    return "ok" if ret >= 0 else errno_name(-ret)


def x32_call(number, *args):
    return outcome(libc.syscall(ctypes.c_long(X32_BIT | number),
                                *[ctypes.c_long(a) for a in args]))


def probe(prefix, slave):
    byte = ctypes.c_char(b"x")
    # TIOCLINUX's argument points at its subcode; 3 is TIOCL_PASTESEL.
    subcode = ctypes.c_char(b"\x03")
    for label, request, argument in (
        ("tiocsti", termios.TIOCSTI, byte),
        ("tiocsti_high", termios.TIOCSTI | HIGH, byte),
        ("tioclinux", termios.TIOCLINUX, subcode),
        ("tioclinux_high", termios.TIOCLINUX | HIGH, subcode),
    ):
        print(f"{prefix}{label}={ioctl64(slave, request, ctypes.byref(argument))}",
              flush=True)
    winsize = ctypes.create_string_buffer(struct.calcsize("HHHH"))
    print(f"{prefix}winsize={ioctl64(slave, termios.TIOCGWINSZ, winsize)}", flush=True)
    calls = (
        ("i386_getpid", lambda: i386_call(I386_NR_GETPID)),
        ("i386_tiocsti", lambda: i386_call(I386_NR_IOCTL, slave, termios.TIOCSTI)),
        ("i386_tioclinux", lambda: i386_call(I386_NR_IOCTL, slave, termios.TIOCLINUX)),
        ("x32_getpid", lambda: x32_call(X32_NR_GETPID)),
        ("x32_tiocsti", lambda: x32_call(X32_NR_IOCTL, slave, termios.TIOCSTI, 0)),
        ("x32_tioclinux", lambda: x32_call(X32_NR_IOCTL, slave, termios.TIOCLINUX, 0)),
    )
    for label, call in calls:
        result = in_own_process(call) if MACHINE == "x86_64" else "not-proven-here"
        print(f"{prefix}{label}={result}", flush=True)
    if MACHINE == "aarch64":
        for label in ("arm_getpid", "arm_tiocsti", "arm_tioclinux"):
            print(f"{prefix}{label}=not-proven-here", flush=True)


pid = os.fork()
if pid == 0:
    os.setsid()
    master, slave = os.openpty()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    probe("", slave)
    grandchild = os.fork()
    if grandchild == 0:
        probe("child_", slave)
        os._exit(0)
    _, status = os.waitpid(grandchild, 0)
    os._exit(os.waitstatus_to_exitcode(status))
_, status = os.waitpid(pid, 0)
raise SystemExit(os.waitstatus_to_exitcode(status))
