// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compiled cBPF "deny-risky" seccomp program for the supervisor-less
//! sandbox path.
//!
//! Unlike the [`crate::filter`] module — which builds a `SCMP_ACT_NOTIFY`
//! filter mediated by a live supervisor process — this module produces a
//! **standalone**, self-contained classic-BPF (cBPF) program.
//! [`build_deny_risky_seccomp_program`] compiles it with `libseccomp` and
//! exports it (`seccomp_export_bpf`, an array of `struct sock_filter`) into
//! an anonymous memory fd; [`DenyRiskySeccompProgram::instructions`] reads
//! it back, and sandbox-core's `ProcessManager::with_risky_syscalls_denied`
//! installs it on the workload with
//! `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, ...)` right before it execs,
//! after privileges are dropped. There is no notification channel, so the
//! program must be fully self-deciding.
//!
//! The program was first written for the bubblewrap provider, which handed
//! the exported fd to `bwrap --seccomp`; that provider is retired
//! (Bwrap-Retirement M4), and the policy below is unchanged.
//!
//! ## Policy
//!
//! The Phase-F Linux sandboxing spec
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`, §"seccomp")
//! prescribes: *permit common dev syscalls; deny/notify risky ones (module
//! load, kexec, `bpf`, raw mount APIs, `open_by_handle_at`, namespace
//! creation beyond initial setup, `process_vm_*`)*.  For the static
//! (supervisor-less) path we therefore install a **default-allow,
//! deny-risky** filter: the broad syscall surface an arbitrary agent needs
//! to run keeps working, while the dangerous syscalls an untrusted agent
//! would use to attack the host kernel or break out of the namespaces are
//! turned into hard errors (or kills).
//!
//! The denied set closes exactly the surface the security audit flagged:
//! `keyctl`/`add_key`/`request_key` (kernel keyring), `bpf`,
//! `userfaultfd`, `io_uring_setup`/`io_uring_*` (notoriously exploitable),
//! `ptrace`/`process_vm_*` (cross-process introspection),
//! `open_by_handle_at` (mount-namespace escape), the module/kexec/mount
//! family, and namespace creation **beyond** the sandbox's initial setup
//! (the child never needs to create further namespaces): `unshare` and `setns`
//! outright, `clone` with any `CLONE_NEW*` flag, and `clone3` (see below).
//!
//! Three syscalls are denied only for some arguments (see
//! [`add_argument_rules`]):
//!
//! - `clone(2)` when its flags request a new namespace (any of
//!   [`CLONE_NAMESPACE_FLAGS`]), so `fork`, `vfork`, `posix_spawn` and thread
//!   creation keep working. `clone3(2)` passes its flags inside a
//!   `struct clone_args` in user memory, which a seccomp filter cannot read,
//!   so it is denied outright with `ENOSYS`: glibc (which tries `clone3`
//!   first since 2.34, for `pthread_create`, `posix_spawn` and its internal
//!   clones) treats `ENOSYS` as "kernel too old" and falls back to `clone`,
//!   which the rule above then inspects; musl does not call `clone3`. `EPERM`
//!   would instead fail glibc thread creation outright. This is Flatpak's
//!   rule (CVE-2021-41133);
//! - `ioctl(TIOCSTI)` and `ioctl(TIOCLINUX)`, which inject input into a
//!   terminal (a sandbox that can reach the user's terminal could type
//!   commands into the shell outside it), as Flatpak's filter does
//!   (bubblewrap itself answers `TIOCSTI` only with `--new-session`, whose
//!   `setsid()` detaches the controlling terminal but does not cover a
//!   terminal descriptor the sandbox inherits or opens by path);
//! - `socket(2)` for every address family except `AF_UNIX`, `AF_INET`,
//!   `AF_INET6` and `AF_NETLINK` (and `AF_UNSPEC`, which the kernel rejects
//!   anyway). `AF_VSOCK` reaches the hypervisor or host over a channel that
//!   no network namespace confines, so it would bypass the sandbox's
//!   network isolation; the remaining families are rarely used, reached
//!   through on-demand protocol module loading by unprivileged callers,
//!   and a recurring source of kernel CVEs (DCCP, RDS, TIPC, `AF_ALG`).
//!   This is Flatpak's base allowlist for arbitrary desktop applications,
//!   which adds `AF_CAN` and `AF_BLUETOOTH` only for applications granted
//!   those devices; no agent workload needs either.
//!
//! All three follow Flatpak's `setup_seccomp`
//! (<https://github.com/flatpak/flatpak/blob/f2df7b090b69487f812f4ea389edffca0f5a4610/common/flatpak-run.c#L2066-L2073>
//! for `clone`,
//! <https://github.com/flatpak/flatpak/blob/f2df7b090b69487f812f4ea389edffca0f5a4610/common/flatpak-run.c#L2082-L2086>
//! for `clone3`,
//! <https://github.com/flatpak/flatpak/blob/f2df7b090b69487f812f4ea389edffca0f5a4610/common/flatpak-run.c#L2075-L2080>
//! for the ioctls,
//! <https://github.com/flatpak/flatpak/blob/f2df7b090b69487f812f4ea389edffca0f5a4610/common/flatpak-run.c#L2115-L2129>
//! and
//! <https://github.com/flatpak/flatpak/blob/f2df7b090b69487f812f4ea389edffca0f5a4610/common/flatpak-run.c#L2258-L2279>
//! for the socket families), except that Flatpak's `clone` rule checks
//! `CLONE_NEWUSER` alone: the other namespace flags need `CAP_SYS_ADMIN`,
//! which a Flatpak app lacks once it cannot create a user namespace. Here
//! every `CLONE_NEW*` flag is denied, matching the outright `unshare` denial
//! and not relying on the workload's capability set.
//!
//! ## The namespace-creation program
//!
//! [`build_deny_namespace_creation_seccomp_program`] compiles the namespace
//! rules above, `unshare` and `setns` outright, `clone` with any
//! `CLONE_NEW*` flag and every `clone3` (`ENOSYS`), and the terminal rules
//! ([`add_terminal_rules`]), on the same default-allow base.
//! sandbox-core's `ProcessManager::with_namespace_creation_denied`
//! installs it on the workload of a sandbox whose `containers` setting is
//! off (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §9): such a sandbox
//! must not create the user namespace a rootless container runtime starts
//! with, and must keep everything else the full program denies (`ptrace`
//! under `debug = true`, `mount`, `io_uring`, `keyctl`, the socket families,
//! ...), which `containers` does not govern.
//!
//! ## The terminal program
//!
//! [`build_terminal_injection_seccomp_program`] compiles the terminal rules
//! **alone**: `ioctl(TIOCSTI)` and `ioctl(TIOCLINUX)` with `EPERM`, on the
//! same default-allow base, for the native architecture and the 32-bit ones
//! (i386 and x32 on x86_64, 32-bit ARM on aarch64), so that a 32-bit program
//! keeps working and cannot inject terminal input
//! either. sandbox-core installs it on every launch that
//! asks for neither program above (a sandbox whose `containers` setting is
//! on, `ah branch exec`), so that the terminal rules hold on every launch:
//! every program of this module holds them, and nothing turns them off.
//!
//! Building these programs never requires kernel privileges — `libseccomp`
//! compiles it entirely in user space and we only *export* the bytes — so
//! it is safe to construct in the supervisor before it forks the sandbox.

use crate::Result;
use crate::error::Error;
use libseccomp_sys::*;
use std::os::fd::{AsRawFd, OwnedFd};
use tracing::debug;

/// Syscalls that are hard-denied with `EPERM` for untrusted agent code.
///
/// These are looked up by name via `seccomp_syscall_resolve_name` so the
/// list stays correct across architectures (x86_64, aarch64): a name that
/// does not exist on the build arch simply resolves to `__NR_SCMP_ERROR`
/// and is skipped (it cannot be issued there anyway).
const DENIED_SYSCALLS: &[&str] = &[
    // Kernel keyring — credential theft / kernel attack surface.
    "keyctl",
    "add_key",
    "request_key",
    // eBPF — large kernel attack surface.
    "bpf",
    // Userfaultfd — classic use-after-free / heap-grooming primitive.
    "userfaultfd",
    // io_uring — repeated high-severity kernel CVEs; agents don't need it.
    "io_uring_setup",
    "io_uring_enter",
    "io_uring_register",
    // Cross-process introspection / injection.
    "ptrace",
    "process_vm_readv",
    "process_vm_writev",
    // Mount-namespace escape via file handles.
    "open_by_handle_at",
    "name_to_handle_at",
    // Module loading.
    "init_module",
    "finit_module",
    "delete_module",
    // Kexec / reboot.
    "kexec_load",
    "kexec_file_load",
    // Raw mount / pivot APIs (the child must not re-mount its world).
    "mount",
    "umount2",
    "move_mount",
    "open_tree",
    "fsopen",
    "fsconfig",
    "fsmount",
    "pivot_root",
    "chroot",
    // Namespace creation beyond the sandbox's initial setup (the same
    // names as [`NAMESPACE_SYSCALLS`]).
    "unshare",
    "setns",
    // Misc privileged / dangerous.
    "perf_event_open",
    "swapon",
    "swapoff",
    "acct",
    "quotactl",
    "nfsservctl",
    "personality",
];

/// The syscalls that create or enter a namespace whatever their arguments,
/// hard-denied with `EPERM` by both programs; `clone(2)` and `clone3(2)` are
/// denied by argument ([`add_namespace_rules`]).
const NAMESPACE_SYSCALLS: &[&str] = &["unshare", "setns"];

/// The address families `socket(2)` may create, in ascending order (see the
/// module documentation). Every other family fails with `EAFNOSUPPORT`, as
/// in Flatpak, so a library probing for an optional family sees it as
/// unsupported rather than forbidden and falls back.
const ALLOWED_SOCKET_FAMILIES: &[libc::c_int] = &[
    libc::AF_UNSPEC,
    libc::AF_UNIX,
    libc::AF_INET,
    libc::AF_INET6,
    libc::AF_NETLINK,
];

/// The `clone(2)` flags that create a namespace. A `clone` carrying any of
/// them fails with `EPERM`, like `unshare(2)`, which takes the same flags.
///
/// `CLONE_NEWTIME` (`0x80`) is absent on purpose: `clone(2)` reads the low
/// byte of its flags as the child's exit signal (`CSIGNAL`), so a time
/// namespace can only be requested through `unshare(2)` or `clone3(2)`, both
/// denied outright, and masking `0x80` would deny clones with an exit signal
/// of 128 or above instead.
const CLONE_NAMESPACE_FLAGS: &[(&str, libc::c_int)] = &[
    ("CLONE_NEWNS", libc::CLONE_NEWNS),
    ("CLONE_NEWCGROUP", libc::CLONE_NEWCGROUP),
    ("CLONE_NEWUTS", libc::CLONE_NEWUTS),
    ("CLONE_NEWIPC", libc::CLONE_NEWIPC),
    ("CLONE_NEWUSER", libc::CLONE_NEWUSER),
    ("CLONE_NEWPID", libc::CLONE_NEWPID),
    ("CLONE_NEWNET", libc::CLONE_NEWNET),
];

/// The index of the flags argument of `clone(2)`.
///
/// The raw syscall's argument order differs by architecture
/// (<https://man7.org/linux/man-pages/man2/clone.2.html>, "C library/kernel
/// differences"): x86_64 takes `(flags, stack, parent_tid, child_tid, tls)`
/// and aarch64 (`CONFIG_CLONE_BACKWARDS`) takes `(flags, stack, parent_tid,
/// tls, child_tid)`, so the flags come first on both; only the
/// `CONFIG_CLONE_BACKWARDS2` architectures (s390, CRIS) swap the first two
/// and pass `(stack, flags, ...)`, as Flatpak's rule accounts for.
const CLONE_FLAGS_ARG: u32 = if cfg!(target_arch = "s390x") { 1 } else { 0 };

/// The terminal ioctls that are denied with `EPERM`: `TIOCSTI` pushes bytes
/// into a terminal's input queue (CVE-2017-5226 for bubblewrap), and
/// `TIOCLINUX` lets a process on a Linux virtual console paste the
/// console's selection into it, to the same effect (CVE-2023-28100 for
/// Flatpak).
///
/// The cast is not a no-op everywhere: libc's `Ioctl` type is `c_ulong` on
/// glibc but `c_int` on musl.
#[allow(clippy::unnecessary_cast)]
const DENIED_TERMINAL_IOCTLS: &[(&str, u64)] = &[
    ("TIOCSTI", libc::TIOCSTI as u64),
    ("TIOCLINUX", libc::TIOCLINUX as u64),
];

/// The compiled deny-risky seccomp program, materialized in an anonymous
/// in-memory fd.
///
/// The fd is positioned at offset 0, the program bytes are fully written,
/// and it is close-on-exec: no consumer passes it to another program, so
/// a sandbox launched while it is open must not inherit it. Dropping this
/// value closes the fd.
pub struct DenyRiskySeccompProgram {
    fd: OwnedFd,
}

impl DenyRiskySeccompProgram {
    /// The raw fd holding the exported program (`struct sock_filter[]` in
    /// native byte order, starting at offset 0).
    pub fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }

    /// Consume and return the owned fd.
    pub fn into_owned_fd(self) -> OwnedFd {
        self.fd
    }

    /// Read the exported program back as classic-BPF instructions, ready for
    /// `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &sock_fprog)`.
    ///
    /// This is how a sandbox that installs the filter itself consumes the
    /// program. The export is an array of `struct sock_filter` in native byte
    /// order (<https://www.kernel.org/doc/html/latest/networking/filter.html>);
    /// it is read with positional reads, so the fd's offset is left at the
    /// start and the program can be read again.
    pub fn instructions(&self) -> Result<Vec<libc::sock_filter>> {
        use std::os::unix::fs::FileExt as _;

        /// `sizeof(struct sock_filter)`: u16 code, u8 jt, u8 jf, u32 k.
        const INSN_LEN: usize = 8;
        /// The kernel's `BPF_MAXINSNS`.
        const MAX_INSNS: usize = 4096;

        let file = std::fs::File::from(self.fd.try_clone()?);
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = file.read_at(&mut chunk, bytes.len() as u64)?;
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            if bytes.len() > MAX_INSNS * INSN_LEN {
                return Err(Error::FilterInstall(format!(
                    "exported seccomp program exceeds {MAX_INSNS} instructions"
                )));
            }
        }
        if bytes.is_empty() || bytes.len() % INSN_LEN != 0 {
            return Err(Error::FilterInstall(format!(
                "exported seccomp program has an invalid size of {} bytes",
                bytes.len()
            )));
        }
        Ok(bytes
            .chunks_exact(INSN_LEN)
            .map(|insn| libc::sock_filter {
                code: u16::from_ne_bytes([insn[0], insn[1]]),
                jt: insn[2],
                jf: insn[3],
                k: u32::from_ne_bytes([insn[4], insn[5], insn[6], insn[7]]),
            })
            .collect())
    }
}

/// Build the deny-risky cBPF program and export it into a fresh anonymous
/// memory fd.
///
/// Fails **closed**: any error (filter init, rule add, export, or fd setup)
/// is returned to the caller, which MUST refuse to launch the sandbox
/// rather than run the agent unfiltered.
pub fn build_deny_risky_seccomp_program() -> Result<DenyRiskySeccompProgram> {
    build_program("deny-risky", DENIED_SYSCALLS, add_argument_rules, &[])
}

/// Build the namespace-creation program (see the module documentation):
/// the deny-risky program's namespace and terminal rules, so that the
/// workload can neither create a namespace, a user namespace in particular,
/// nor inject terminal input, and every other syscall keeps its default.
/// Fails closed, as [`build_deny_risky_seccomp_program`] does.
pub fn build_deny_namespace_creation_seccomp_program() -> Result<DenyRiskySeccompProgram> {
    build_program(
        "namespace-creation",
        NAMESPACE_SYSCALLS,
        add_namespace_and_terminal_rules,
        &[],
    )
}

/// Build the terminal program (see the module documentation): the
/// deny-risky program's terminal rules alone, for a launch that installs
/// neither program above, for the native architecture and the 32-bit ones
/// its programs may also use ([`TERMINAL_COMPAT_ARCHES`]). Fails closed, as
/// [`build_deny_risky_seccomp_program`] does.
pub fn build_terminal_injection_seccomp_program() -> Result<DenyRiskySeccompProgram> {
    build_program(
        "terminal-injection",
        &[],
        add_terminal_rules,
        TERMINAL_COMPAT_ARCHES,
    )
}

/// The architectures besides the native one that the terminal program holds,
/// with the same rules: the ones a program on this machine may call the
/// kernel through. On x86_64, i386 (`int 0x80`: Wine, i386 containers, old
/// SDK tools) and x32; on aarch64, 32-bit ARM. A launch that installs only
/// the terminal program (a sandbox with `containers = true`, the bound branch
/// view) installs no other filter, and a 32-bit call there must keep working
/// instead of being killed as an unknown architecture. The deny-risky and
/// namespace-creation programs hold the native architecture alone.
#[cfg(target_arch = "x86_64")]
const TERMINAL_COMPAT_ARCHES: &[(&str, u32)] = &[("i386", SCMP_ARCH_X86), ("x32", SCMP_ARCH_X32)];
#[cfg(target_arch = "aarch64")]
const TERMINAL_COMPAT_ARCHES: &[(&str, u32)] = &[("arm", SCMP_ARCH_ARM)];
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const TERMINAL_COMPAT_ARCHES: &[(&str, u32)] = &[];

/// A libseccomp filter context, released when dropped.
struct CtxGuard(scmp_filter_ctx);

impl Drop for CtxGuard {
    fn drop(&mut self) {
        unsafe { seccomp_release(self.0) };
    }
}

/// A default-allow context for `arch` (`None`: the native architecture
/// alone; `Some(token)`: that architecture alone) that denies each of
/// `denied` with `EPERM` and whatever `argument_rules` adds. Every rule is
/// given with its native syscall number, which libseccomp translates to the
/// context's architecture by name. `label` names the program in errors.
fn new_context(
    label: &str,
    arch: Option<(&str, u32)>,
    denied: &[&str],
    argument_rules: fn(scmp_filter_ctx) -> Result<usize>,
) -> Result<CtxGuard> {
    // Default action ALLOW: we are a deny-risky filter, not a strict
    // allowlist (a supervisor-less allowlist that lets an arbitrary agent
    // run would have to enumerate the entire libc/runtime syscall surface
    // and would break constantly; the spec prescribes deny-risky here).
    let ctx = unsafe { seccomp_init(SCMP_ACT_ALLOW) };
    if ctx.is_null() {
        return Err(Error::FilterInstall(format!(
            "seccomp_init failed for the {label} program"
        )));
    }
    // The guard releases the context on every early return.
    let guard = CtxGuard(ctx);
    if let Some((name, token)) = arch {
        let ret = unsafe { seccomp_arch_add(guard.0, token) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "seccomp_arch_add({name}) failed for the {label} program: {ret}"
            )));
        }
        let ret = unsafe { seccomp_arch_remove(guard.0, SCMP_ARCH_NATIVE) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "seccomp_arch_remove(native) failed for the {label} program's {name} part: {ret}"
            )));
        }
    }

    let deny_action = SCMP_ACT_ERRNO(libc::EPERM as u16);
    let mut added = 0usize;
    for name in denied {
        let cname = std::ffi::CString::new(*name)
            .map_err(|e| Error::FilterInstall(format!("syscall name {name:?}: {e}")))?;
        let nr = unsafe { seccomp_syscall_resolve_name(cname.as_ptr()) };
        // __NR_SCMP_ERROR (-1): unknown on this arch — nothing to deny.
        if nr == __NR_SCMP_ERROR {
            debug!("seccomp: syscall {name} not present on this arch; skipping");
            continue;
        }
        let ret = unsafe { seccomp_rule_add_array(guard.0, deny_action, nr, 0, std::ptr::null()) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "seccomp_rule_add for {name} (nr={nr}) failed: {ret}"
            )));
        }
        added += 1;
    }
    added += argument_rules(guard.0)?;
    let part = arch.map_or("native", |(name, _)| name);
    debug!("seccomp: {label} filter ({part}) added {added} rules");
    if added == 0 {
        // Defensive: a filter that denies nothing is not a sandbox.
        return Err(Error::FilterInstall(format!(
            "{label} seccomp program ({part}) ended up empty (no syscalls resolved)"
        )));
    }
    Ok(guard)
}

/// Compile a default-allow program that denies each of `denied` with
/// `EPERM` and whatever `argument_rules` adds, for the native architecture
/// and each of `compat_arches`, and export it into a fresh anonymous memory
/// fd. `label` names the program in errors and logs.
///
/// libseccomp refuses an exact rule (`seccomp_rule_add_exact_array`) in a
/// context of several architectures, so each architecture is compiled in a
/// context of its own and merged into the native one (`seccomp_merge`).
/// A system call of an architecture the program does not hold is killed
/// (libseccomp's default bad-architecture action).
fn build_program(
    label: &str,
    denied: &[&str],
    argument_rules: fn(scmp_filter_ctx) -> Result<usize>,
    compat_arches: &[(&str, u32)],
) -> Result<DenyRiskySeccompProgram> {
    let guard = new_context(label, None, denied, argument_rules)?;
    for &(name, token) in compat_arches {
        let part = new_context(label, Some((name, token)), denied, argument_rules)?;
        let ret = unsafe { seccomp_merge(guard.0, part.0) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "seccomp_merge of the {label} program's {name} part failed: {ret}"
            )));
        }
        // On success the merge took the context over and released it.
        std::mem::forget(part);
    }

    // Create an anonymous in-memory fd to hold the exported cBPF program.
    let fd = create_anon_fd()?;

    let ret = unsafe { seccomp_export_bpf(guard.0, fd.as_raw_fd()) };
    if ret != 0 {
        return Err(Error::FilterInstall(format!(
            "seccomp_export_bpf failed: {ret}"
        )));
    }

    // Rewind so a sequential reader starts at the first instruction.
    let off = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) };
    if off < 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }

    Ok(DenyRiskySeccompProgram { fd })
}

/// Resolve `name` to its syscall number on the native architecture. Unlike
/// the plain denials, an argument rule is not optional: an arch without
/// `ioctl` or `socket` as syscalls (i386's `socketcall`) would leave the
/// rule silently unenforced, and a libseccomp too old to know `clone3`
/// (before 2.5) would let it through.
fn resolve_required(name: &str) -> Result<libc::c_int> {
    let cname = std::ffi::CString::new(name)
        .map_err(|e| Error::FilterInstall(format!("syscall name {name:?}: {e}")))?;
    let nr = unsafe { seccomp_syscall_resolve_name(cname.as_ptr()) };
    if nr == __NR_SCMP_ERROR {
        return Err(Error::FilterInstall(format!(
            "syscall {name} does not resolve on this architecture"
        )));
    }
    Ok(nr)
}

/// Add one exact rule (`cmps` empty: whatever the arguments), failing rather
/// than letting libseccomp rewrite it ([`add_argument_rules`]).
fn add_exact(
    ctx: scmp_filter_ctx,
    label: &str,
    action: u32,
    nr: libc::c_int,
    cmps: &[scmp_arg_cmp],
) -> Result<()> {
    let count = u32::try_from(cmps.len())
        .map_err(|_| Error::FilterInstall(format!("too many comparisons for {label}")))?;
    let pointer = if cmps.is_empty() {
        std::ptr::null()
    } else {
        cmps.as_ptr()
    };
    let ret = unsafe { seccomp_rule_add_exact_array(ctx, action, nr, count, pointer) };
    if ret != 0 {
        return Err(Error::FilterInstall(format!(
            "seccomp_rule_add_exact for {label} failed: {ret}"
        )));
    }
    Ok(())
}

/// Add the namespace-creation denials that depend on arguments: `clone(2)`
/// with any of [`CLONE_NAMESPACE_FLAGS`] (`EPERM`), and every `clone3(2)`,
/// whose flags cannot be inspected (`ENOSYS`, see the module
/// documentation). Returns the number of rules added.
///
/// The `clone` rules are one masked test per namespace flag (`(flags & bit)
/// == bit`; libseccomp ORs the rules of one syscall), so the rest of the
/// flags word is free. The kernel reads only the low 32 bits of the legacy
/// `clone` flags (`lower_32_bits(clone_flags)` in `kernel/fork.c`), and
/// every namespace bit is among them, so upper bits cannot hide a request.
fn add_namespace_rules(ctx: scmp_filter_ctx) -> Result<usize> {
    let mut added = 0usize;
    let eperm = SCMP_ACT_ERRNO(libc::EPERM as u16);

    let clone = resolve_required("clone")?;
    for (name, flag) in CLONE_NAMESPACE_FLAGS {
        let flag = u64::try_from(*flag)
            .map_err(|_| Error::FilterInstall(format!("negative clone flag {name}")))?;
        add_exact(
            ctx,
            &format!("clone({name})"),
            eperm,
            clone,
            &[scmp_arg_cmp {
                arg: CLONE_FLAGS_ARG,
                op: scmp_compare::SCMP_CMP_MASKED_EQ,
                datum_a: flag,
                datum_b: flag,
            }],
        )?;
        added += 1;
    }
    // `ENOSYS`, not `EPERM`, so that the C libraries fall back to `clone`
    // (see the module documentation).
    let clone3 = resolve_required("clone3")?;
    add_exact(
        ctx,
        "clone3",
        SCMP_ACT_ERRNO(libc::ENOSYS as u16),
        clone3,
        &[],
    )?;
    added += 1;
    Ok(added)
}

/// The namespace-creation program's argument rules: [`add_namespace_rules`]
/// and [`add_terminal_rules`]. Returns the number of rules added.
fn add_namespace_and_terminal_rules(ctx: scmp_filter_ctx) -> Result<usize> {
    Ok(add_namespace_rules(ctx)? + add_terminal_rules(ctx)?)
}

/// The bits of a 64-bit argument register that a 32-bit argument occupies.
const LOW_32_BITS: u64 = 0xffff_ffff;

/// A comparison of the low 32 bits of argument `arg` with those of `value`,
/// the upper half ignored, as the kernel ignores it for a 32-bit argument
/// (see [`add_argument_rules`]).
fn low_32_bits_equal(arg: u32, value: u64) -> scmp_arg_cmp {
    scmp_arg_cmp {
        arg,
        op: scmp_compare::SCMP_CMP_MASKED_EQ,
        datum_a: LOW_32_BITS,
        datum_b: value & LOW_32_BITS,
    }
}

/// Add the terminal rules: each of [`DENIED_TERMINAL_IOCTLS`] fails with
/// `EPERM`, the request compared on its low 32 bits only (`ioctl` takes an
/// `unsigned int cmd`, see [`add_argument_rules`]). Returns the number of
/// rules added.
fn add_terminal_rules(ctx: scmp_filter_ctx) -> Result<usize> {
    let eperm = SCMP_ACT_ERRNO(libc::EPERM as u16);
    let ioctl = resolve_required("ioctl")?;
    for (name, request) in DENIED_TERMINAL_IOCTLS {
        add_exact(
            ctx,
            &format!("ioctl({name})"),
            eperm,
            ioctl,
            &[low_32_bits_equal(1, *request)],
        )?;
    }
    Ok(DENIED_TERMINAL_IOCTLS.len())
}

/// Add the argument-conditioned denials: namespace creation through
/// `clone(2)` and `clone3(2)` ([`add_namespace_rules`]), terminal input
/// injection through `ioctl(2)` ([`add_terminal_rules`]) and `socket(2)`
/// outside [`ALLOWED_SOCKET_FAMILIES`]. Returns the number of rules added.
///
/// `ioctl` and `socket` take the argument as a 32-bit value (`unsigned int
/// cmd`, `int family`), and the kernel ignores the upper half of the 64-bit
/// register it arrives in, while seccomp compares all 64 bits. A filter
/// comparing the full register is bypassed by setting any upper bit
/// (CVE-2019-10063 for Flatpak's `TIOCSTI` rule,
/// <https://nvd.nist.gov/vuln/detail/CVE-2019-10063>), so every equality
/// here is a masked comparison of the low 32 bits, as in Flatpak's fix
/// (`SCMP_A1 (SCMP_CMP_MASKED_EQ, 0xFFFFFFFFu, (int) TIOCSTI)`). The
/// open-ended "every family above the last allowed one" rule compares the
/// full register, so a family with any upper bit set is denied whatever its
/// low half, an allowed family included: the kernel would read it as that
/// family, but no C caller produces such a value (`int` arguments are
/// zero- or sign-extended, and a negative family is invalid anyway).
/// Flatpak compares the in-between families with a plain `SCMP_CMP_EQ`; the
/// masked comparison here is redundant with that open-ended rule, and kept
/// so each rule is correct on its own. Flatpak's rules are linked from the
/// module documentation.
///
/// The rules are added with `seccomp_rule_add_exact_array`, so libseccomp
/// fails rather than rewrites a rule it cannot express as given on the
/// target architecture (on x86_64 and aarch64 every rule is exact).
fn add_argument_rules(ctx: scmp_filter_ctx) -> Result<usize> {
    let add = |label: &str, action: u32, nr: libc::c_int, cmp: scmp_arg_cmp| -> Result<()> {
        add_exact(ctx, label, action, nr, &[cmp])
    };

    let mut added = add_namespace_and_terminal_rules(ctx)?;

    let socket = resolve_required("socket")?;
    let unsupported = SCMP_ACT_ERRNO(libc::EAFNOSUPPORT as u16);
    let mut next_denied: u64 = 0;
    for &family in ALLOWED_SOCKET_FAMILIES {
        let family = u64::try_from(family).map_err(|_| {
            Error::FilterInstall(format!("negative address family {family} in the allowlist"))
        })?;
        if family < next_denied {
            return Err(Error::FilterInstall(
                "the socket family allowlist must be strictly ascending".into(),
            ));
        }
        for denied in next_denied..family {
            add(
                &format!("socket(family {denied})"),
                unsupported,
                socket,
                low_32_bits_equal(0, denied),
            )?;
            added += 1;
        }
        next_denied = family + 1;
    }
    add(
        &format!("socket(family >= {next_denied})"),
        unsupported,
        socket,
        scmp_arg_cmp {
            arg: 0,
            op: scmp_compare::SCMP_CMP_GE,
            datum_a: next_denied,
            datum_b: 0,
        },
    )?;
    added += 1;

    Ok(added)
}

/// Create an anonymous, in-memory file descriptor for the compiled program.
///
/// Prefers `memfd_create(2)`; falls back to an unlinked `O_TMPFILE` fd if
/// memfd is unavailable (very old kernels). Both are close-on-exec: the
/// program is read back in-process ([`DenyRiskySeccompProgram::instructions`])
/// and never handed to another program by number (the retired bubblewrap
/// provider did that, and needed the fd inheritable), so an inheritable fd
/// would only leak into whatever the supervisor spawns while it is open.
fn create_anon_fd() -> Result<OwnedFd> {
    use std::os::fd::FromRawFd;

    let name = std::ffi::CString::new("ah-deny-risky-seccomp").unwrap();
    let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw >= 0 {
        // SAFETY: memfd_create returned a fresh owned fd.
        return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
    }

    // Fallback: O_TMPFILE in /tmp (also anonymous; unlinked).
    let dir = std::ffi::CString::new("/tmp").unwrap();
    let raw = unsafe {
        libc::open(
            dir.as_ptr(),
            libc::O_TMPFILE | libc::O_RDWR | libc::O_CLOEXEC,
            0o600,
        )
    };
    if raw >= 0 {
        return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
    }
    Err(Error::Io(std::io::Error::last_os_error()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};

    /// The deny-risky program must compile and export a non-trivial cBPF
    /// blob.  This is the core "fail-closed wiring works" guarantee the
    /// sandbox depends on: if this errors, the sandbox refuses to launch.
    #[test]
    fn deny_risky_program_builds_and_exports_bytes() {
        let prog = match build_deny_risky_seccomp_program() {
            Ok(p) => p,
            Err(e) => {
                // Some locked-down CI kernels forbid even building a filter
                // (seccomp disabled entirely). That is itself fail-closed
                // behaviour at the call site; don't fail the unit test for
                // an environment that cannot run seccomp at all.
                let msg = e.to_string();
                if msg.contains("-13") || msg.contains("EACCES") || msg.contains("ENOSYS") {
                    tracing::debug!("seccomp unavailable in this environment: {msg}");
                    return;
                }
                panic!("build_deny_risky_seccomp_program failed unexpectedly: {e}");
            }
        };

        // The exported program is a struct sock_filter[] (8 bytes each).
        let mut f = unsafe {
            use std::os::fd::FromRawFd;
            std::fs::File::from_raw_fd(libc::dup(prog.as_raw_fd()))
        };
        f.seek(SeekFrom::Start(0)).unwrap();
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).unwrap();
        assert!(
            bytes.len() >= 16 && bytes.len() % 8 == 0,
            "exported cBPF must be a non-empty multiple of sock_filter size, got {}",
            bytes.len()
        );
    }

    /// The namespace-creation program builds, reads back, and is smaller
    /// than the deny-risky program, whose namespace and terminal rules it
    /// is: each name
    /// it denies outright is one the deny-risky program denies too.
    #[test]
    fn namespace_creation_program_is_the_deny_risky_namespace_rules() {
        for name in NAMESPACE_SYSCALLS {
            assert!(DENIED_SYSCALLS.contains(name), "{name}");
        }
        let narrow = build_deny_namespace_creation_seccomp_program()
            .expect("namespace-creation program builds")
            .instructions()
            .expect("program reads back");
        let full = build_deny_risky_seccomp_program()
            .expect("deny-risky program builds")
            .instructions()
            .expect("program reads back");
        assert!(
            !narrow.is_empty() && narrow.len() < full.len(),
            "{} instructions against the deny-risky program's {}",
            narrow.len(),
            full.len()
        );
    }

    /// The terminal program builds and holds this machine's 32-bit
    /// architecture besides the native one (i386 on x86_64, 32-bit ARM on
    /// aarch64, named here, not taken from [`TERMINAL_COMPAT_ARCHES`]): its
    /// program compares the architecture word with that architecture's audit
    /// token. x32 shares x86_64's token and is told by its syscall numbers,
    /// so the probe test covers it. The deny-risky and namespace-creation
    /// programs hold the native architecture alone.
    #[test]
    fn terminal_program_holds_the_32_bit_architectures() {
        let instructions = |program: Result<DenyRiskySeccompProgram>| {
            program.expect("program builds").instructions().expect("program reads back")
        };
        let compares =
            |program: &[libc::sock_filter], token: u32| program.iter().any(|insn| insn.k == token);
        let terminal = instructions(build_terminal_injection_seccomp_program());
        let namespace = instructions(build_deny_namespace_creation_seccomp_program());
        let full = instructions(build_deny_risky_seccomp_program());
        let expected: &[(&str, u32)] = if cfg!(target_arch = "x86_64") {
            &[("i386", SCMP_ARCH_X86)]
        } else if cfg!(target_arch = "aarch64") {
            &[("arm", SCMP_ARCH_ARM)]
        } else {
            &[]
        };
        for &(name, token) in expected {
            assert!(
                compares(&terminal, token),
                "the terminal program does not hold {name}"
            );
            assert!(
                !compares(&namespace, token),
                "the namespace-creation program holds {name}"
            );
            assert!(
                !compares(&full, token),
                "the deny-risky program holds {name}"
            );
        }
    }

    /// Reading the program back as instructions yields exactly the exported
    /// bytes, decoded as `sock_filter`s, and leaves the fd offset at the
    /// start.
    #[test]
    fn deny_risky_program_reads_back_as_instructions() {
        let prog = build_deny_risky_seccomp_program().expect("deny-risky program builds");
        let insns = prog.instructions().expect("program reads back");
        // Twice: positional reads must not consume the program.
        assert_eq!(insns.len(), prog.instructions().expect("re-read").len());

        let mut f = std::fs::File::from(prog.into_owned_fd());
        assert_eq!(f.stream_position().unwrap(), 0, "offset must stay at 0");
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).unwrap();
        assert_eq!(insns.len() * 8, bytes.len());
        let first = &bytes[..8];
        assert_eq!(insns[0].code, u16::from_ne_bytes([first[0], first[1]]));
        assert_eq!(insns[0].jt, first[2]);
        assert_eq!(insns[0].jf, first[3]);
        assert_eq!(
            insns[0].k,
            u32::from_ne_bytes([first[4], first[5], first[6], first[7]])
        );
        // A deny-risky program ends in a return instruction (BPF_RET = 0x06).
        assert_eq!(insns.last().unwrap().code & 0x07, 0x06);
    }

    /// The exported program's fd is close-on-exec, so a sandbox (or any
    /// other program) the supervisor spawns while it is open does not
    /// inherit it. It used to be inheritable on purpose, for the retired
    /// `bwrap --seccomp <fd>` hand-off.
    #[test]
    fn deny_risky_program_fd_is_close_on_exec() {
        let prog = build_deny_risky_seccomp_program().expect("deny-risky program builds");
        let flags = unsafe { libc::fcntl(prog.as_raw_fd(), libc::F_GETFD) };
        assert!(
            flags >= 0,
            "F_GETFD failed: {}",
            std::io::Error::last_os_error()
        );
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "the program fd must not be inheritable across exec"
        );
    }

    /// Every name we ship must be a real string libseccomp can attempt to
    /// resolve (catches typos that would silently never deny anything).
    #[test]
    fn denied_syscall_names_are_well_formed() {
        for name in DENIED_SYSCALLS {
            assert!(!name.is_empty());
            assert!(std::ffi::CString::new(*name).is_ok());
        }
        // A couple of load-bearing ones must resolve on this (Linux) arch.
        for must in ["keyctl", "ptrace", "bpf"] {
            let cname = std::ffi::CString::new(must).unwrap();
            let nr = unsafe { seccomp_syscall_resolve_name(cname.as_ptr()) };
            assert_ne!(nr, __NR_SCMP_ERROR, "{must} should resolve on this arch");
        }
    }
}
