// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a launch adds to slirp4netns's own confinement
//! (`--enable-sandbox --enable-seccomp`, see [`super::Slirp4netnsFeatures`])
//! before it runs it.
//!
//! slirp4netns's main process stays in the host's network namespace: that is
//! where it opens the connections it makes on the sandbox's behalf. Its own
//! seccomp filter is a denylist that allows `socket(2)` and `connect(2)`, and
//! the read-only `/run` of its sandbox does not stop `connect(2)` on a Unix
//! socket there. A slirp4netns that a libslirp bug turned against its host
//! therefore still reached every Unix socket of the launcher's uid: the
//! session bus (`StartTransientUnit` runs a command outside every sandbox),
//! agent sockets, abstract sockets, and with a root launcher the Docker socket
//! and the system bus (audit #464). This module takes that reach away, and
//! keeps out the libslirp releases with published holes (audit #465):
//!
//! - [`SocketFilter`]: a seccomp filter installed on slirp4netns before it
//!   execs, so it covers the whole process tree from its first instruction.
//!   `socket(2)` may create `AF_INET` and `AF_INET6` sockets only (all
//!   slirp4netns and libslirp create without `--api-socket`, which a launch
//!   never passes), `socketpair(2)` only the `AF_UNIX` `SOCK_STREAM` pair
//!   slirp4netns hands its tap helper (a datagram pair could still be
//!   `sendto`'d to any Unix datagram path), `io_uring` (which can create and
//!   connect sockets without `socket(2)`) and the keyring calls (the
//!   launcher uid's keys) fail, and a call of another ABI (x32, i386
//!   `int 0x80`, whose `socketcall(2)` hides its arguments) kills it;
//! - [`inherit_only`]: slirp4netns inherits the standard streams, the user
//!   namespace descriptor and the ready pipe, and nothing else, so no socket
//!   a library of the launcher left open (and not close-on-exec) reaches it;
//! - [`LIBSLIRP_VERSION_FLOOR`]: a slirp4netns whose libslirp is older, or
//!   that does not say, is refused, unless the host's own
//!   [`HOST_SLIRP4NETNS_POLICY_PATH`] accepts that exact version (a
//!   distribution that backports fixes without changing the version).
//!
//! What this does NOT stop: TCP and UDP to the host's loopback, link-local
//! and metadata addresses. A seccomp filter cannot read the address
//! `connect(2)`, `sendto(2)` and `sendmsg(2)` take (it is behind a pointer,
//! <https://man7.org/linux/man-pages/man2/seccomp.2.html>), and Landlock's
//! network rules match ports, not addresses; no rootless barrier exists for
//! them (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7).

use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nix::libc;
use tracing::warn;

use crate::Result;
use crate::error::Error;

// ---------------------------------------------------------------------------
// The socket filter (audit #464)
// ---------------------------------------------------------------------------

/// `offsetof(struct seccomp_data, nr)`
/// (<https://man7.org/linux/man-pages/man2/seccomp.2.html>).
const SECCOMP_DATA_NR: u32 = 0;
/// `offsetof(struct seccomp_data, arch)`.
const SECCOMP_DATA_ARCH: u32 = 4;
/// The offset of the low 32 bits of `args[n]` (`args` starts at 16 and holds
/// six `__u64`). `socket` and `socketpair` take `int family` and `int type`,
/// and the kernel reads only those 32 bits of the register, so the filter
/// compares exactly them: comparing the full register would be bypassed by
/// setting an upper bit (CVE-2019-10063 for Flatpak's filter).
const fn seccomp_data_arg_low(n: u32) -> u32 {
    16 + 8 * n + if cfg!(target_endian = "big") { 4 } else { 0 }
}

/// The `AUDIT_ARCH_*` value of the architecture this launcher runs as
/// (`EM_*` | `__AUDIT_ARCH_64BIT` | `__AUDIT_ARCH_LE`, `linux/audit.h`); a
/// system call of any other ABI is killed.
#[cfg(target_arch = "x86_64")]
const NATIVE_AUDIT_ARCH: Option<u32> = Some(0xC000_003E);
#[cfg(target_arch = "aarch64")]
const NATIVE_AUDIT_ARCH: Option<u32> = Some(0xC000_00B7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const NATIVE_AUDIT_ARCH: Option<u32> = None;

/// x32 system calls run on x86_64 with `AUDIT_ARCH_X86_64` and this bit set
/// in their number (`__X32_SYSCALL_BIT`), so the arch check alone lets them
/// through. The filter kills every number at or above it.
#[cfg(target_arch = "x86_64")]
const X32_SYSCALL_BIT: Option<u32> = Some(0x4000_0000);
#[cfg(not(target_arch = "x86_64"))]
const X32_SYSCALL_BIT: Option<u32> = None;

/// `SOCK_TYPE_MASK` (`linux/net.h`): the type bits of `socket(2)`'s and
/// `socketpair(2)`'s `type`, without `SOCK_NONBLOCK` and `SOCK_CLOEXEC`.
const SOCK_TYPE_MASK: u32 = 0xf;

/// System calls that fail with `EPERM` (as in the workload's deny-risky
/// filter): `io_uring` creates and connects sockets through its own
/// operations (`IORING_OP_SOCKET`, `IORING_OP_CONNECT`), out of the socket
/// rules' sight, and the keyring calls reach the launcher uid's keys.
/// slirp4netns, libslirp and GLib call none of them.
const DENIED_SYSCALLS: [libc::c_long; 6] = [
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
];

/// Where a jump of [`Insn`] lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    Allow,
    Kill,
    NoFamily,
    NoSocketType,
    Denied,
    Socketpair,
}

/// A jump target: the next instruction, or a label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Branch {
    Next,
    To(Label),
}

/// One instruction of a classic BPF program before its jumps are resolved
/// (<https://www.kernel.org/doc/html/latest/networking/filter.html>).
#[derive(Debug, Clone, Copy)]
enum Insn {
    /// `A = seccomp_data[offset]` (32 bits).
    Load(u32),
    /// `A &= k`.
    And(u32),
    /// `if A == k` then the first branch, else the second.
    JumpEq(u32, Branch, Branch),
    /// `if A >= k` then the first branch, else the second.
    JumpGe(u32, Branch, Branch),
    /// Marks where jumps to the label land; emits nothing.
    Mark(Label),
    /// Return the seccomp action.
    Return(u32),
}

/// Resolve the labels of `insns` into a program. Classic BPF jumps forward
/// only, by at most 255 instructions, which the program here never needs.
fn assemble(insns: &[Insn]) -> std::result::Result<Vec<libc::sock_filter>, String> {
    let mut marks = Vec::new();
    let mut pc = 0usize;
    for insn in insns {
        match insn {
            Insn::Mark(label) => marks.push((*label, pc)),
            _ => pc += 1,
        }
    }
    let offset = |from: usize, branch: Branch| -> std::result::Result<u8, String> {
        let Branch::To(label) = branch else {
            return Ok(0);
        };
        let to = marks
            .iter()
            .find(|(mark, _)| *mark == label)
            .map(|(_, at)| *at)
            .ok_or_else(|| format!("label {label:?} is not marked"))?;
        to.checked_sub(from + 1)
            .and_then(|jump| u8::try_from(jump).ok())
            .ok_or_else(|| format!("jump from {from} to {label:?} ({to}) is out of range"))
    };
    let mut program = Vec::with_capacity(pc);
    for insn in insns {
        let at = program.len();
        let (code, jt, jf, k) = match *insn {
            Insn::Mark(_) => continue,
            Insn::Load(offset) => (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, offset),
            Insn::And(k) => (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, 0, 0, k),
            Insn::JumpEq(k, then, otherwise) => (
                libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
                offset(at, then)?,
                offset(at, otherwise)?,
                k,
            ),
            Insn::JumpGe(k, then, otherwise) => (
                libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K,
                offset(at, then)?,
                offset(at, otherwise)?,
                k,
            ),
            Insn::Return(action) => (libc::BPF_RET | libc::BPF_K, 0, 0, action),
        };
        let code = u16::try_from(code).map_err(|_| format!("opcode {code:#x} is too wide"))?;
        program.push(libc::sock_filter { code, jt, jf, k });
    }
    Ok(program)
}

/// `SECCOMP_RET_ERRNO` with `errno`.
fn ret_errno(errno: libc::c_int) -> u32 {
    libc::SECCOMP_RET_ERRNO | (errno as u32 & libc::SECCOMP_RET_DATA)
}

/// The filter's instructions for `arch` (see [`SocketFilter`]).
fn socket_filter_insns(arch: u32) -> Vec<Insn> {
    use Branch::{Next, To};
    let mut insns = vec![
        Insn::Load(SECCOMP_DATA_ARCH),
        Insn::JumpEq(arch, Next, To(Label::Kill)),
        Insn::Load(SECCOMP_DATA_NR),
    ];
    if let Some(bit) = X32_SYSCALL_BIT {
        insns.push(Insn::JumpGe(bit, To(Label::Kill), Next));
    }
    for nr in DENIED_SYSCALLS {
        insns.push(Insn::JumpEq(nr as u32, To(Label::Denied), Next));
    }
    insns.extend([
        Insn::JumpEq(libc::SYS_socketpair as u32, To(Label::Socketpair), Next),
        Insn::JumpEq(libc::SYS_socket as u32, Next, To(Label::Allow)),
        // socket(2): the family, `args[0]`.
        Insn::Load(seccomp_data_arg_low(0)),
        Insn::JumpEq(libc::AF_INET as u32, To(Label::Allow), Next),
        Insn::JumpEq(libc::AF_INET6 as u32, To(Label::Allow), To(Label::NoFamily)),
        // socketpair(2): `AF_UNIX`, `SOCK_STREAM` (flags aside).
        Insn::Mark(Label::Socketpair),
        Insn::Load(seccomp_data_arg_low(0)),
        Insn::JumpEq(libc::AF_UNIX as u32, Next, To(Label::NoFamily)),
        Insn::Load(seccomp_data_arg_low(1)),
        Insn::And(SOCK_TYPE_MASK),
        Insn::JumpEq(
            libc::SOCK_STREAM as u32,
            To(Label::Allow),
            To(Label::NoSocketType),
        ),
        Insn::Mark(Label::Allow),
        Insn::Return(libc::SECCOMP_RET_ALLOW),
        Insn::Mark(Label::Kill),
        Insn::Return(libc::SECCOMP_RET_KILL_PROCESS),
        // As in the workload's filter and systemd's RestrictAddressFamilies=:
        // an unsupported family, not a forbidden one, so a library probing
        // for one falls back.
        Insn::Mark(Label::NoFamily),
        Insn::Return(ret_errno(libc::EAFNOSUPPORT)),
        Insn::Mark(Label::NoSocketType),
        Insn::Return(ret_errno(libc::ESOCKTNOSUPPORT)),
        Insn::Mark(Label::Denied),
        Insn::Return(ret_errno(libc::EPERM)),
    ]);
    insns
}

/// The seccomp filter a launch installs on slirp4netns before it execs (see
/// the module documentation for its rules and for what it cannot stop).
///
/// It stacks with slirp4netns's own filter, which the kernel evaluates as
/// well, taking the stricter answer: this one never allows what that one
/// kills.
#[derive(Clone)]
pub struct SocketFilter {
    program: Vec<libc::sock_filter>,
}

impl std::fmt::Debug for SocketFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketFilter")
            .field("instructions", &self.program.len())
            .finish()
    }
}

impl PartialEq for SocketFilter {
    fn eq(&self, other: &Self) -> bool {
        let raw = |p: &[libc::sock_filter]| -> Vec<(u16, u8, u8, u32)> {
            p.iter().map(|i| (i.code, i.jt, i.jf, i.k)).collect()
        };
        raw(&self.program) == raw(&other.program)
    }
}

impl Eq for SocketFilter {}

impl SocketFilter {
    /// Build the filter for the architecture this launcher runs as. An
    /// architecture it has no filter for refuses the launch.
    pub fn new() -> Result<Self> {
        let arch = NATIVE_AUDIT_ARCH.ok_or_else(|| {
            Error::Execution(format!(
                "sandbox network setup cannot be honoured: there is no slirp4netns socket filter \
                 for {}; refusing to run the command with internet access",
                std::env::consts::ARCH
            ))
        })?;
        let program = assemble(&socket_filter_insns(arch)).map_err(|e| {
            Error::Execution(format!(
                "sandbox network setup cannot be honoured: slirp4netns's socket filter does not \
                 assemble ({e}); refusing to run the command with internet access"
            ))
        })?;
        Ok(Self { program })
    }

    /// Install the filter on the calling thread, after `PR_SET_NO_NEW_PRIVS`,
    /// which an unprivileged process needs for it. Async-signal-safe (a
    /// `pre_exec` closure calls it): two system calls on the program built
    /// before the fork, and OS errors only.
    pub fn install(&self) -> std::io::Result<()> {
        // SAFETY: integer arguments only.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        super::install_syscall_filter(&self.program)
    }
}

/// The highest descriptor number [`inherit_only`] walks on a kernel without
/// `CLOSE_RANGE_CLOEXEC`: the soft `RLIMIT_NOFILE`, read before the fork.
pub fn descriptor_limit() -> RawFd {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid, writable `rlimit`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return 1024;
    }
    RawFd::try_from(limit.rlim_cur).unwrap_or(RawFd::MAX)
}

/// Leave the program this process execs next only the standard streams and
/// `keep`: mark every other descriptor close-on-exec, and clear the flag on
/// `keep`. Async-signal-safe (a `pre_exec` closure calls it).
///
/// Uses `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)` (Linux 5.11+), and on an
/// older kernel marks each descriptor below `fd_limit` (see
/// [`descriptor_limit`]). See
/// <https://man7.org/linux/man-pages/man2/close_range.2.html>.
pub fn inherit_only(keep: &[RawFd], fd_limit: RawFd) -> std::io::Result<()> {
    // SAFETY: changes descriptor flags of this process only.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
            return Err(err);
        }
        for fd in 3..fd_limit {
            // SAFETY: as above; a closed descriptor answers EBADF, ignored.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    for &fd in keep {
        // SAFETY: as above.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The libslirp version floor (audit #465)
// ---------------------------------------------------------------------------

/// A libslirp release number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibslirpVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for LibslirpVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl LibslirpVersion {
    /// Read `X.Y.Z` from the start of `text`, ignoring what follows the
    /// third number (`slirp_version_string()` appends the git description to
    /// a build from git since libslirp 4.3.0, e.g. `4.3.1-12-gabcdef`).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().splitn(3, '.');
        let number = |part: &str| -> Option<u32> {
            let digits = part.len() - part.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            part[..digits].parse().ok()
        };
        let major = parts.next().filter(|p| p.chars().all(|c| c.is_ascii_digit()))?;
        let minor = parts.next().filter(|p| p.chars().all(|c| c.is_ascii_digit()))?;
        let patch = parts.next()?;
        Some(Self {
            major: number(major)?,
            minor: number(minor)?,
            patch: number(patch)?,
        })
    }
}

/// The oldest libslirp a launch runs.
///
/// libslirp 4.6.0 (2021-06-14) fixed the last of the buffer overflows with a
/// CVE before 2026 (CVE-2021-3592, CVE-2021-3593, CVE-2021-3594 and
/// CVE-2021-3595). Older releases also lack the fixes for CVE-2020-1983
/// (4.3.0, a use-after-free in `ip_reass`), CVE-2020-10756 (4.3.1) and
/// CVE-2020-29129 (4.4.0), and before 4.1.0 libslirp ran `tcp_emu`, the
/// source of several more, by default (libslirp's `CHANGELOG.md`,
/// <https://gitlab.freedesktop.org/slirp/libslirp/-/blob/master/CHANGELOG.md>).
///
/// Later releases fix guest-reachable holes too: CVE-2026-9539 (4.9.2, TCP
/// urgent data) and CVE-2026-95507 (4.9.5, NCSI OEM commands; CVE-2026-95508
/// in the same release needs IPv6, which slirp4netns leaves off). The floor
/// stays below them because this repository's own pinned nixpkgs ships
/// libslirp 4.9.1 (slirp4netns 1.3.3): raising it refuses internet access in
/// the dev shell, the tests and the session images until that pin moves.
pub const LIBSLIRP_VERSION_FLOOR: LibslirpVersion = LibslirpVersion {
    major: 4,
    minor: 6,
    patch: 0,
};

/// The libslirp version string in the output of `slirp4netns --version`,
/// whose `libslirp: X.Y.Z` line exists since slirp4netns v1.0.0 ("version
/// output is runc-compatible and machine-parsable", `version()` in its
/// `main.c`).
pub fn reported_libslirp(version_output: &str) -> Option<&str> {
    version_output
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("libslirp:"))
        .map(str::trim)
        .filter(|version| !version.is_empty())
}

/// The host's own file that can accept a libslirp below
/// [`LIBSLIRP_VERSION_FLOOR`], for a distribution that backports the fixes
/// without changing the version:
///
/// ```toml
/// # The exact strings `slirp4netns --version` prints after `libslirp:`.
/// accept-libslirp-versions = ["4.4.0"]
/// ```
///
/// Like the cloud-metadata opt-out (`/etc/agent-harbor/sandbox-network.toml`),
/// it is a file of its own, not a key of the layered configuration, so no
/// task, project, repository or user layer, variable or flag can set it. It
/// is honoured only when root owns it and its directory and neither group
/// nor others can write either (as `sudo` treats `sudoers`), and it is read
/// without following a symlink; otherwise it is ignored, with a warning.
pub const HOST_SLIRP4NETNS_POLICY_PATH: &str = "/etc/agent-harbor/slirp4netns.toml";

/// The largest policy file read; a larger one is ignored.
const HOST_POLICY_MAX_LEN: u64 = 64 * 1024;

/// The keys of [`HOST_SLIRP4NETNS_POLICY_PATH`]; any other is an error.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct HostSlirpPolicyFile {
    #[serde(default)]
    accept_libslirp_versions: Vec<String>,
}

/// The libslirp versions below the floor that the host accepts, and the
/// file that accepts them (see [`HOST_SLIRP4NETNS_POLICY_PATH`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostSlirpPolicy {
    accepted: Vec<String>,
    source: Option<PathBuf>,
}

impl HostSlirpPolicy {
    /// The host's policy, from [`HOST_SLIRP4NETNS_POLICY_PATH`] owned by root.
    pub fn load_host() -> Self {
        Self::load(Path::new(HOST_SLIRP4NETNS_POLICY_PATH), 0)
    }

    /// The policy in `path`, honoured only when `owner` owns it and its
    /// directory and neither group nor others can write either. A missing
    /// file accepts nothing; any other problem accepts nothing and warns.
    pub fn load(path: &Path, owner: u32) -> Self {
        match Self::read(path, owner) {
            Ok(Some(accepted)) => Self {
                accepted,
                source: Some(path.to_path_buf()),
            },
            Ok(None) => Self::default(),
            Err(reason) => {
                warn!(
                    "ignoring {}: {reason}; no libslirp below {LIBSLIRP_VERSION_FLOOR} is accepted",
                    path.display()
                );
                Self::default()
            }
        }
    }

    fn read(path: &Path, owner: u32) -> std::result::Result<Option<Vec<String>>, String> {
        use std::io::Read as _;
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("it cannot be opened without following a link: {e}")),
        };
        let trusted = |what: &str, meta: &std::fs::Metadata| {
            if meta.uid() != owner {
                Err(format!(
                    "{what} is owned by uid {}, not {owner}",
                    meta.uid()
                ))
            } else if meta.mode() & 0o022 != 0 {
                Err(format!(
                    "{what} is writable by its group or others (mode {:o})",
                    meta.mode() & 0o7777
                ))
            } else {
                Ok(())
            }
        };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("it is not a regular file".to_string());
        }
        trusted("the file", &meta)?;
        let dir = path.parent().ok_or("it has no directory")?;
        let dir_meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
        if !dir_meta.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        trusted("its directory", &dir_meta)?;
        let mut text = String::new();
        file.take(HOST_POLICY_MAX_LEN + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if text.len() as u64 > HOST_POLICY_MAX_LEN {
            return Err(format!("it is larger than {HOST_POLICY_MAX_LEN} bytes"));
        }
        let parsed: HostSlirpPolicyFile = toml::from_str(&text).map_err(|e| e.to_string())?;
        Ok(Some(parsed.accept_libslirp_versions))
    }

    /// Whether the host accepts the libslirp that reports `version` (an
    /// exact match of the reported string).
    pub fn accepts(&self, version: &str) -> bool {
        self.accepted.iter().any(|accepted| accepted == version)
    }
}

/// Check the libslirp of the slirp4netns at `program` against
/// [`LIBSLIRP_VERSION_FLOOR`], from the output of its `--version`, refusing
/// one below it (or that does not say) unless the host policy
/// `load_policy` returns (read only then) accepts that version, which is
/// logged.
pub fn check_libslirp(
    program: &Path,
    version_output: &str,
    load_policy: &dyn Fn() -> HostSlirpPolicy,
) -> Result<()> {
    let Some(reported) = reported_libslirp(version_output) else {
        return Err(Error::Execution(format!(
            "sandbox network setup cannot be honoured: `{} --version` does not report its \
             libslirp (slirp4netns v1.0.0 or newer does), so it cannot be checked against \
             libslirp {LIBSLIRP_VERSION_FLOOR}, the oldest one run; refusing to run the command \
             with internet access",
            program.display()
        )));
    };
    match LibslirpVersion::parse(reported) {
        Some(version) if version >= LIBSLIRP_VERSION_FLOOR => return Ok(()),
        _ => {}
    }
    let policy = load_policy();
    if policy.accepts(reported) {
        warn!(
            "running {} with libslirp {reported}, older than {LIBSLIRP_VERSION_FLOOR} (the fixes \
             for CVE-2020-1983 and CVE-2021-3592 to CVE-2021-3595), because {} accepts it",
            program.display(),
            policy.source.as_deref().map_or_else(
                || "the host policy".to_string(),
                |p| p.display().to_string()
            )
        );
        return Ok(());
    }
    Err(Error::Execution(format!(
        "sandbox network setup cannot be honoured: {} uses libslirp {reported}, older than \
         {LIBSLIRP_VERSION_FLOOR}, the oldest one run (it lacks the fixes for CVE-2020-1983 and \
         CVE-2021-3592 to CVE-2021-3595, holes in the code that parses the sandbox's packets on \
         the host); refusing to run the command with internet access. A host whose libslirp \
         {reported} carries those fixes can accept it in {HOST_SLIRP4NETNS_POLICY_PATH}: \
         accept-libslirp-versions = [\"{reported}\"]",
        program.display()
    )))
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// How long a launch waits for `slirp4netns --help` or `--version` (each
/// prints a few lines at once); one that takes longer is stopped and refused.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Run `program arg` with no input and return what it printed (standard
/// output, then standard error), refusing one that cannot run, fails, or
/// does not finish within `timeout`.
pub fn probe_output(program: &Path, arg: &str, timeout: Duration) -> Result<String> {
    probe_command_output(std::process::Command::new(program), program, arg, timeout)
}

/// [`probe_output`] for a `command` already built to run `program` (a
/// launch's resolved helper runs with its fixed environment and `argv[0]`;
/// see `network_helpers::helper_command`): `arg` is appended to it.
pub(crate) fn probe_command_output(
    mut command: std::process::Command,
    program: &Path,
    arg: &str,
    timeout: Duration,
) -> Result<String> {
    use std::io::Read as _;
    use std::process::Stdio;
    let refuse = |what: String| {
        Error::Execution(format!(
            "sandbox network setup cannot be honoured: `{} {arg}` {what}; refusing to run the \
             command with internet access",
            program.display()
        ))
    };
    command
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ah_process_output::spawn(&mut command)
        .map_err(|e| refuse(format!("could not be run ({e})")))?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(refuse(format!("did not finish within {timeout:?}")));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(refuse(format!("could not be waited for ({e})")));
            }
        }
    };
    let mut printed = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_end(&mut printed);
    }
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_end(&mut printed);
    }
    if !status.success() {
        return Err(refuse(format!("ended with {status}")));
    }
    Ok(String::from_utf8_lossy(&printed).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An operation a forked child runs: a raw system call result.
    type Op = fn() -> libc::c_long;

    /// How a forked child's operation ended.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Outcome {
        Ok,
        Errno(i32),
        Killed(i32),
    }

    /// The raw convention of a system call's result: a value, or `-errno`.
    fn raw(rc: libc::c_long) -> libc::c_long {
        if rc < 0 {
            -libc::c_long::from(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            rc
        }
    }

    /// Run `op` in a forked child, under `filter` when given, and report how
    /// it ended. `op` returns a raw system call result and must not allocate
    /// (the test process is multithreaded).
    fn outcome_of(filter: Option<&SocketFilter>, op: Op) -> Outcome {
        // SAFETY: the child makes system calls only and ends with `_exit`.
        match unsafe { nix::unistd::fork() }.expect("fork") {
            nix::unistd::ForkResult::Child => {
                if let Some(filter) = filter {
                    if filter.install().is_err() {
                        // SAFETY: ends the child.
                        unsafe { libc::_exit(255) };
                    }
                }
                let rc = op();
                let code = if rc >= 0 {
                    0
                } else {
                    (-rc).clamp(1, 254) as i32
                };
                // SAFETY: ends the child.
                unsafe { libc::_exit(code) };
            }
            nix::unistd::ForkResult::Parent { child } => {
                match nix::sys::wait::waitpid(child, None).expect("waitpid") {
                    nix::sys::wait::WaitStatus::Exited(_, 255) => {
                        panic!("the socket filter could not be installed")
                    }
                    nix::sys::wait::WaitStatus::Exited(_, 0) => Outcome::Ok,
                    nix::sys::wait::WaitStatus::Exited(_, errno) => Outcome::Errno(errno),
                    nix::sys::wait::WaitStatus::Signaled(_, signal, _) => {
                        Outcome::Killed(signal as i32)
                    }
                    other => panic!("unexpected wait status {other:?}"),
                }
            }
        }
    }

    /// The outcome without the filter, then with it.
    fn baseline_and_filtered(op: Op) -> (Outcome, Outcome) {
        let filter = SocketFilter::new().expect("socket filter");
        (outcome_of(None, op), outcome_of(Some(&filter), op))
    }

    fn socket(family: libc::c_int, kind: libc::c_int) -> libc::c_long {
        // SAFETY: plain system call.
        raw(unsafe { libc::socket(family, kind, 0) }.into())
    }

    fn socketpair(family: libc::c_int, kind: libc::c_int) -> libc::c_long {
        let mut pair = [0; 2];
        // SAFETY: `pair` holds two descriptors.
        raw(unsafe { libc::socketpair(family, kind, 0, pair.as_mut_ptr()) }.into())
    }

    /// slirp4netns keeps what it creates: its `AF_INET` and `AF_INET6`
    /// sockets and the `AF_UNIX` stream pair of its tap helper.
    #[test]
    fn socket_filter_lets_slirp4netns_create_what_it_uses() {
        let ops: [(&str, Op); 5] = [
            ("AF_INET stream", || {
                socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK)
            }),
            ("AF_INET datagram", || {
                socket(libc::AF_INET, libc::SOCK_DGRAM)
            }),
            ("AF_INET ping", || {
                // SAFETY: plain system call.
                raw(
                    unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) }
                        .into(),
                )
            }),
            ("AF_INET6 datagram", || {
                socket(libc::AF_INET6, libc::SOCK_DGRAM)
            }),
            ("AF_UNIX stream pair", || {
                socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC)
            }),
        ];
        for (name, op) in ops {
            let (baseline, filtered) = baseline_and_filtered(op);
            assert_eq!(filtered, baseline, "{name}: the filter must not change it");
        }
        let (baseline, _) = baseline_and_filtered(|| socket(libc::AF_INET, libc::SOCK_STREAM));
        assert_eq!(baseline, Outcome::Ok, "an AF_INET socket works here");
    }

    /// Every other family fails with `EAFNOSUPPORT`: Unix sockets (path and
    /// abstract alike), netlink, packet and vsock among them.
    #[test]
    fn socket_filter_refuses_unix_and_other_families() {
        let ops: [(&str, Op, bool); 6] = [
            (
                "AF_UNIX stream",
                || socket(libc::AF_UNIX, libc::SOCK_STREAM),
                true,
            ),
            (
                "AF_UNIX datagram",
                || socket(libc::AF_UNIX, libc::SOCK_DGRAM),
                true,
            ),
            (
                "AF_UNIX seqpacket",
                || socket(libc::AF_UNIX, libc::SOCK_SEQPACKET),
                true,
            ),
            (
                "AF_NETLINK",
                || socket(libc::AF_NETLINK, libc::SOCK_RAW),
                true,
            ),
            (
                "AF_PACKET",
                || socket(libc::AF_PACKET, libc::SOCK_RAW),
                false,
            ),
            (
                "AF_VSOCK",
                || socket(libc::AF_VSOCK, libc::SOCK_STREAM),
                false,
            ),
        ];
        for (name, op, works_unfiltered) in ops {
            let (baseline, filtered) = baseline_and_filtered(op);
            if works_unfiltered {
                assert_eq!(baseline, Outcome::Ok, "{name} works without the filter");
            }
            assert_eq!(filtered, Outcome::Errno(libc::EAFNOSUPPORT), "{name}");
        }
    }

    /// The filter reads the family from the low 32 bits only, as the kernel
    /// does: an upper bit neither hides a Unix socket nor refuses an Internet
    /// one.
    #[test]
    fn socket_filter_reads_the_family_as_the_kernel_does() {
        let (baseline, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe {
                libc::syscall(
                    libc::SYS_socket,
                    (1u64 << 32) | libc::AF_UNIX as u64,
                    libc::SOCK_STREAM,
                    0,
                )
            })
        });
        assert_eq!(baseline, Outcome::Ok, "the kernel reads it as AF_UNIX");
        assert_eq!(filtered, Outcome::Errno(libc::EAFNOSUPPORT));
        let (baseline, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe {
                libc::syscall(
                    libc::SYS_socket,
                    (1u64 << 32) | libc::AF_INET as u64,
                    libc::SOCK_STREAM,
                    0,
                )
            })
        });
        assert_eq!((baseline, filtered), (Outcome::Ok, Outcome::Ok));
    }

    /// A datagram or seqpacket pair (which `sendto` could aim at any Unix
    /// datagram path) and a pair of another family are refused.
    #[test]
    fn socket_filter_refuses_other_socket_pairs() {
        let (baseline, filtered) =
            baseline_and_filtered(|| socketpair(libc::AF_UNIX, libc::SOCK_DGRAM));
        assert_eq!(baseline, Outcome::Ok);
        assert_eq!(filtered, Outcome::Errno(libc::ESOCKTNOSUPPORT));
        let (baseline, filtered) =
            baseline_and_filtered(|| socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET));
        assert_eq!(baseline, Outcome::Ok);
        assert_eq!(filtered, Outcome::Errno(libc::ESOCKTNOSUPPORT));
        let (_, filtered) = baseline_and_filtered(|| socketpair(libc::AF_INET, libc::SOCK_STREAM));
        assert_eq!(filtered, Outcome::Errno(libc::EAFNOSUPPORT));
    }

    /// `io_uring` and the keyring calls fail with `EPERM`.
    #[test]
    fn socket_filter_denies_io_uring_and_keyrings() {
        let (baseline, filtered) = baseline_and_filtered(|| {
            // `struct io_uring_params` is 120 bytes; zeroed, it asks for defaults.
            let mut params = [0u8; 120];
            // SAFETY: `params` is a writable `io_uring_params`.
            raw(unsafe { libc::syscall(libc::SYS_io_uring_setup, 1u32, params.as_mut_ptr()) })
        });
        if std::fs::read_to_string("/proc/sys/kernel/io_uring_disabled")
            .is_ok_and(|v| v.trim() == "0")
        {
            assert_eq!(
                baseline,
                Outcome::Ok,
                "io_uring works without the filter here"
            );
        }
        assert_eq!(filtered, Outcome::Errno(libc::EPERM), "io_uring_setup");
        let (_, filtered) = baseline_and_filtered(|| {
            // KEYCTL_GET_KEYRING_ID (0) of KEY_SPEC_USER_KEYRING (-4).
            // SAFETY: plain system call.
            raw(unsafe { libc::syscall(libc::SYS_keyctl, 0, -4i32, 0) })
        });
        assert_eq!(filtered, Outcome::Errno(libc::EPERM), "keyctl");
    }

    /// A system call of the x32 ABI kills the process, as one through
    /// `int 0x80` (i386, whose `socket` could otherwise create a Unix socket
    /// out of the rules' sight) does.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn socket_filter_kills_calls_of_other_abis() {
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call (x32 `socket`).
            raw(unsafe {
                libc::syscall(
                    0x4000_0000 | libc::SYS_socket,
                    libc::AF_UNIX,
                    libc::SOCK_STREAM,
                    0,
                )
            })
        });
        assert_eq!(
            filtered,
            Outcome::Killed(libc::SIGSYS),
            "an x32 system call"
        );
        let (baseline, filtered) = baseline_and_filtered(|| {
            let ret: u64;
            // SAFETY: the i386 `socket` (359) through `int 0x80`; `rbx`,
            // which LLVM reserves, is swapped around the call.
            unsafe {
                std::arch::asm!(
                    "xchg {arg0}, rbx",
                    "int 0x80",
                    "xchg {arg0}, rbx",
                    arg0 = inout(reg) libc::AF_UNIX as u64 => _,
                    inlateout("rax") 359u64 => ret,
                    in("rcx") libc::SOCK_STREAM as u64,
                    in("rdx") 0u64,
                );
            }
            libc::c_long::from(ret as u32 as i32)
        });
        if baseline == Outcome::Ok {
            assert_eq!(
                filtered,
                Outcome::Killed(libc::SIGSYS),
                "an i386 system call"
            );
        } else {
            assert_ne!(
                filtered,
                Outcome::Ok,
                "an i386 system call (no IA-32 emulation here)"
            );
        }
    }

    /// The program assembles, and every label it jumps to is marked.
    #[test]
    fn socket_filter_assembles_for_this_architecture() {
        let filter = SocketFilter::new().expect("socket filter");
        assert!(filter.program.len() > 10);
        let unmarked = assemble(&[Insn::JumpEq(0, Branch::To(Label::Allow), Branch::Next)]);
        assert!(unmarked.is_err(), "a jump to an unmarked label is an error");
    }

    /// Descriptors other than the standard streams and `keep` are marked
    /// close-on-exec; `keep` is cleared.
    #[test]
    fn inherit_only_passes_on_the_kept_descriptors_alone() {
        let (keep_fd, drop_fd) = nix::unistd::pipe().expect("pipe");
        // The kept one close-on-exec, the other not, as a careless library
        // leaves one.
        // SAFETY: plain system calls on descriptors this test owns.
        unsafe {
            libc::fcntl(keep_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(drop_fd, libc::F_SETFD, 0);
        }
        // SAFETY: the child makes system calls only and ends with `_exit`.
        match unsafe { nix::unistd::fork() }.expect("fork") {
            nix::unistd::ForkResult::Child => {
                let flags = |fd| {
                    // SAFETY: plain system call.
                    unsafe { libc::fcntl(fd, libc::F_GETFD) }
                };
                let ok = inherit_only(&[keep_fd], descriptor_limit()).is_ok()
                    && flags(keep_fd) & libc::FD_CLOEXEC == 0
                    && flags(drop_fd) & libc::FD_CLOEXEC != 0
                    && flags(libc::STDERR_FILENO) & libc::FD_CLOEXEC == 0;
                // SAFETY: ends the child.
                unsafe { libc::_exit(if ok { 0 } else { 1 }) };
            }
            nix::unistd::ForkResult::Parent { child } => {
                let status = nix::sys::wait::waitpid(child, None).expect("waitpid");
                let _ = nix::unistd::close(keep_fd);
                let _ = nix::unistd::close(drop_fd);
                assert_eq!(
                    status,
                    nix::sys::wait::WaitStatus::Exited(child, 0),
                    "only the kept descriptor stays inheritable"
                );
            }
        }
    }

    #[test]
    fn libslirp_versions_are_read_from_slirp4netns_version() {
        let output = "slirp4netns version 1.3.8\ncommit: 1326659\nlibslirp: 4.9.8\n\
                      SLIRP_CONFIG_VERSION_MAX: 6\nlibseccomp: 2.5.5\n";
        assert_eq!(reported_libslirp(output), Some("4.9.8"));
        assert_eq!(
            reported_libslirp("slirp4netns version 0.4.3\ncommit: abc\n"),
            None
        );
        assert_eq!(reported_libslirp("libslirp: \n"), None);
        let v = |major, minor, patch| LibslirpVersion {
            major,
            minor,
            patch,
        };
        assert_eq!(LibslirpVersion::parse("4.9.8"), Some(v(4, 9, 8)));
        assert_eq!(LibslirpVersion::parse("4.3.1-12-gabcdef"), Some(v(4, 3, 1)));
        assert_eq!(LibslirpVersion::parse("4.10.0"), Some(v(4, 10, 0)));
        for unreadable in ["", "4.6", "v4.6.0", "4.x.0", "four", "4.6.x"] {
            assert_eq!(LibslirpVersion::parse(unreadable), None, "{unreadable:?}");
        }
        assert!(v(4, 10, 0) > v(4, 9, 8), "versions compare numerically");
    }

    fn version_output(libslirp: &str) -> String {
        format!("slirp4netns version 1.3.8\nlibslirp: {libslirp}\n")
    }

    /// Below the floor, or unreported, is refused; at or above it runs.
    #[test]
    fn libslirp_below_the_floor_is_refused() {
        let program = Path::new("/usr/bin/slirp4netns");
        let none = &HostSlirpPolicy::default;
        for old in ["4.5.0", "4.4.0", "4.1.0", "3.9.9"] {
            let err = check_libslirp(program, &version_output(old), none)
                .expect_err(&format!("libslirp {old} is below the floor"))
                .to_string();
            assert!(err.contains("refusing"), "{err}");
            assert!(err.contains(old) && err.contains("4.6.0"), "{err}");
            assert!(err.contains("CVE-2021-3592") && err.contains(HOST_SLIRP4NETNS_POLICY_PATH));
        }
        let err = check_libslirp(program, "slirp4netns version 0.4.3\n", none)
            .expect_err("an unreported libslirp is refused")
            .to_string();
        assert!(err.contains("does not report its libslirp"), "{err}");
        check_libslirp(program, &version_output("4.6.0-dirty"), none)
            .expect("a 4.6.0 build from a dirty tree is 4.6.0");
        check_libslirp(program, &version_output("4.6"), none)
            .expect_err("an unreadable version is refused");
        for current in ["4.6.0", "4.7.0", "4.9.1", "4.9.8", "4.10.0", "5.0.0"] {
            check_libslirp(program, &version_output(current), none)
                .unwrap_or_else(|e| panic!("libslirp {current} runs: {e}"));
        }
    }

    /// The host's policy accepts exactly the versions it names.
    #[test]
    fn host_policy_accepts_exactly_the_versions_it_names() {
        let program = Path::new("/usr/bin/slirp4netns");
        let policy = HostSlirpPolicy {
            accepted: vec!["4.4.0".to_string()],
            source: Some(PathBuf::from("/etc/agent-harbor/slirp4netns.toml")),
        };
        let load = &|| policy.clone();
        check_libslirp(program, &version_output("4.4.0"), load).expect("accepted");
        check_libslirp(program, &version_output("4.4.1"), load).expect_err("not named");
        check_libslirp(program, "slirp4netns version 0.4.3\n", load).expect_err("unreported");
        // Read only for a libslirp below the floor.
        let unread = &|| -> HostSlirpPolicy { panic!("the policy is read only when needed") };
        check_libslirp(program, &version_output("4.9.8"), unread).expect("current");
    }

    /// A directory that only `owner` can write, holding the policy `text`.
    fn policy_dir(text: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("slirp4netns.toml");
        std::fs::write(&path, text).expect("policy file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        (dir, path)
    }

    /// The policy file is honoured only when its owner alone can write it
    /// and its directory, it is a regular file reached without a symlink, and
    /// it parses with the known key only.
    #[test]
    fn host_policy_file_is_honoured_only_when_trusted() {
        use std::os::unix::fs::PermissionsExt as _;
        let me = nix::unistd::geteuid().as_raw();
        let accepting = "accept-libslirp-versions = [\"4.4.0\"]\n";

        let (_dir, path) = policy_dir(accepting);
        let policy = HostSlirpPolicy::load(&path, me);
        assert!(
            policy.accepts("4.4.0") && !policy.accepts("4.4.1"),
            "{policy:?}"
        );
        assert_eq!(policy.source.as_deref(), Some(path.as_path()));

        assert_eq!(
            HostSlirpPolicy::load(&path.with_file_name("missing.toml"), me),
            HostSlirpPolicy::default()
        );
        assert!(
            !HostSlirpPolicy::load(&path, me.wrapping_add(1)).accepts("4.4.0"),
            "owner"
        );

        for mode in [0o664, 0o646] {
            let (_dir, path) = policy_dir(accepting);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                !HostSlirpPolicy::load(&path, me).accepts("4.4.0"),
                "file mode {mode:o}"
            );
        }
        let (dir, path) = policy_dir(accepting);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(
            !HostSlirpPolicy::load(&path, me).accepts("4.4.0"),
            "group-writable directory"
        );

        let (dir, target) = policy_dir(accepting);
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            !HostSlirpPolicy::load(&link, me).accepts("4.4.0"),
            "a symlink"
        );

        for text in [
            "accept-libslirp-versions = \"4.4.0\"\n",
            "accept-libslirp-version = [\"4.4.0\"]\n",
            "accept-libslirp-versions = [\"4.4.0\"]\nallow-anything = true\n",
            "not toml",
        ] {
            let (_dir, path) = policy_dir(text);
            assert!(
                !HostSlirpPolicy::load(&path, me).accepts("4.4.0"),
                "{text:?}"
            );
        }
        assert_eq!(
            HOST_SLIRP4NETNS_POLICY_PATH,
            "/etc/agent-harbor/slirp4netns.toml"
        );
    }

    /// A probe that does not finish in time is stopped and refused; one that
    /// fails is refused; one that succeeds returns its output.
    #[test]
    fn probes_are_bounded_in_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hang = dir.path().join("hang");
        ah_test_process_tree::write_executable(&hang, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let started = std::time::Instant::now();
        let err = probe_output(&hang, "--version", Duration::from_millis(300))
            .expect_err("a probe that hangs is refused")
            .to_string();
        assert!(
            err.contains("did not finish") && err.contains("refusing"),
            "{err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "it is stopped at the deadline"
        );

        let fail = dir.path().join("fail");
        ah_test_process_tree::write_executable(&fail, "#!/bin/sh\necho no >&2\nexit 3\n").unwrap();
        probe_output(&fail, "--help", PROBE_TIMEOUT).expect_err("a failing probe is refused");

        let ok = dir.path().join("ok");
        ah_test_process_tree::write_executable(&ok, "#!/bin/sh\necho \"libslirp: 4.9.8\"\n")
            .unwrap();
        let printed = probe_output(&ok, "--version", PROBE_TIMEOUT).expect("probe output");
        assert_eq!(reported_libslirp(&printed), Some("4.9.8"));
    }
}
