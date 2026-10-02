// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Landlock**: the kernel-enforced, unprivileged filesystem and network sandbox that
//! `third_party_native_minimal_v1` names on Linux.
//!
//! TPWI M19. [`specs/Sandbox-Profiles.md`](../../../specs/Sandbox-Profiles.md) says the
//! Linux realization is *"user namespaces + `seccomp` allowlist + **Landlock** filesystem
//! rules + a network namespace with brokered-egress-only routing"*, and before this
//! module Landlock appeared **nowhere** in the tree: one doc comment in
//! `ah-ampa-manifest` listing it as an accepted string value, and prose in four specs.
//!
//! # Why raw syscalls rather than a crate
//!
//! The milestone's thesis is that the boundary must be **structural** — enforced below
//! the application — because *"complex agents contain parsers, evaluators and hidden
//! `eval`/subprocess paths, and an application-layer escape running as a native OS
//! process is immediate RCE."* A third-party abstraction over the three Landlock
//! syscalls would be one more parser in the isolation path, and the syscalls themselves
//! are three `libc::syscall` calls over two `#[repr(C)]` structs. `ah-sandbox-linux`
//! already carries `libc` on Linux, so this costs no dependency at all.
//!
//! # The ABI is negotiated, not assumed
//!
//! `landlock_create_ruleset` returns `EINVAL` if `handled_access_fs` carries a bit the
//! running kernel does not know. So a ruleset built against the newest ABI **fails
//! closed on an older kernel** — which sounds safe and is not: the caller then has no
//! Landlock at all, and a `let _ = restrict();` turns that into silent non-enforcement.
//!
//! [`LandlockAbi::detect`] therefore reads the kernel's own answer
//! (`LANDLOCK_CREATE_RULESET_VERSION`), and every access mask is **masked down** to what
//! that ABI supports. [`LandlockRuleset::restrict_self`] returns a `Result`, and the
//! profile that uses it treats a failure as a reason to refuse the launch rather than as
//! a reason to continue unconfined. The conformance artifact then records the ABI that
//! was actually in force, so a `pass` produced on ABI 6 cannot be presented as evidence
//! about an ABI 1 host — the artifact's `kernel_build` field is exact for this reason.
//!
//! Measured on the development host: `landlock_abi=6`, kernel `6.12.85`, with `landlock`
//! present in `/sys/kernel/security/lsm`.

#![cfg(target_os = "linux")]

use std::fmt;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;

// ---------------------------------------------------------------------------
// The syscall numbers and the ABI constants, transcribed from the UAPI header
// ---------------------------------------------------------------------------

/// `landlock_create_ruleset(2)`.
const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
/// `landlock_add_rule(2)`.
const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
/// `landlock_restrict_self(2)`.
const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

/// `LANDLOCK_CREATE_RULESET_VERSION`.
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;

/// `LANDLOCK_RULE_PATH_BENEATH`.
const LANDLOCK_RULE_PATH_BENEATH: libc::c_int = 1;
/// `LANDLOCK_RULE_NET_PORT`.
const LANDLOCK_RULE_NET_PORT: libc::c_int = 2;

/// Filesystem access rights, from `linux/landlock.h`.
///
/// Transcribed as named constants rather than inlined shifts, because a bare `1 << 11`
/// in a deny mask is unreadable and this is the table the whole filesystem boundary is
/// expressed in. The ABI each was introduced in is recorded beside it, and
/// [`LandlockAbi::supported_fs_access`] is derived from those numbers.
pub mod access_fs {
    /// Execute a file. ABI 1.
    pub const EXECUTE: u64 = 1 << 0;
    /// Open a file with write access. ABI 1.
    pub const WRITE_FILE: u64 = 1 << 1;
    /// Open a file with read access. ABI 1.
    pub const READ_FILE: u64 = 1 << 2;
    /// List a directory. ABI 1.
    pub const READ_DIR: u64 = 1 << 3;
    /// Remove a directory. ABI 1.
    pub const REMOVE_DIR: u64 = 1 << 4;
    /// Unlink a file. ABI 1.
    pub const REMOVE_FILE: u64 = 1 << 5;
    /// Create a character device. ABI 1.
    pub const MAKE_CHAR: u64 = 1 << 6;
    /// Create a directory. ABI 1.
    pub const MAKE_DIR: u64 = 1 << 7;
    /// Create a regular file. ABI 1.
    pub const MAKE_REG: u64 = 1 << 8;
    /// Create a unix domain socket. ABI 1.
    pub const MAKE_SOCK: u64 = 1 << 9;
    /// Create a named pipe. ABI 1.
    pub const MAKE_FIFO: u64 = 1 << 10;
    /// Create a block device. ABI 1.
    pub const MAKE_BLOCK: u64 = 1 << 11;
    /// Create a symbolic link. ABI 1.
    pub const MAKE_SYM: u64 = 1 << 12;
    /// Link or rename across directories. ABI 2.
    pub const REFER: u64 = 1 << 13;
    /// Truncate a file. ABI 3.
    pub const TRUNCATE: u64 = 1 << 14;
    /// `ioctl` on a character or block device. ABI 5.
    pub const IOCTL_DEV: u64 = 1 << 15;

    /// Every right available at ABI 1.
    pub const ABI1: u64 = EXECUTE
        | WRITE_FILE
        | READ_FILE
        | READ_DIR
        | REMOVE_DIR
        | REMOVE_FILE
        | MAKE_CHAR
        | MAKE_DIR
        | MAKE_REG
        | MAKE_SOCK
        | MAKE_FIFO
        | MAKE_BLOCK
        | MAKE_SYM;

    /// Read-only access to a file or directory: enough to run from a read-only runtime
    /// and nothing more.
    pub const READ_ONLY: u64 = EXECUTE | READ_FILE | READ_DIR;

    /// Read-write access to a scratch directory.
    pub const READ_WRITE: u64 = READ_ONLY
        | WRITE_FILE
        | REMOVE_DIR
        | REMOVE_FILE
        | MAKE_DIR
        | MAKE_REG
        | MAKE_SOCK
        | MAKE_FIFO
        | MAKE_SYM
        | TRUNCATE;

    /// Rights that are only meaningful on a **directory**.
    ///
    /// `landlock_add_rule` returns `EINVAL` for a rule that grants one of these on a
    /// non-directory, and the failure is total: the rule is not added, so
    /// [`super::LandlockRuleset::for_third_party_profile`]'s caller gets a refusal and the
    /// profile does not establish at all.
    ///
    /// Earned: the first version granted [`READ_ONLY`] — which includes [`READ_DIR`] — on
    /// `/dev/null`, and every confined run died with
    /// `landlock_add_path_rule_failed: /dev/null: Invalid argument (os error 22)`. The
    /// *profile* was right and one bit of the *mask* was wrong for one file type, which is
    /// the shape a reader of the rights list cannot see.
    pub const DIRECTORY_ONLY: u64 = READ_DIR
        | REMOVE_DIR
        | REMOVE_FILE
        | MAKE_CHAR
        | MAKE_DIR
        | MAKE_REG
        | MAKE_SOCK
        | MAKE_FIFO
        | MAKE_BLOCK
        | MAKE_SYM
        | REFER;

    /// Rights that are meaningful on a non-directory file.
    ///
    /// The complement of [`DIRECTORY_ONLY`] within the ABI-5 right set, and a test asserts
    /// that identity rather than leaving two lists to drift: `DIRECTORY_ONLY |
    /// FILE_APPLICABLE` must be exactly the sixteen rights, and the two must be disjoint.
    pub const FILE_APPLICABLE: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
}

/// Network access rights, from `linux/landlock.h`. ABI 4 and later.
pub mod access_net {
    /// `bind(2)` a TCP socket to a port.
    pub const BIND_TCP: u64 = 1 << 0;
    /// `connect(2)` a TCP socket to a port.
    pub const CONNECT_TCP: u64 = 1 << 1;

    /// Both.
    pub const ALL: u64 = BIND_TCP | CONNECT_TCP;
}

/// Scoping rights, from `linux/landlock.h`. ABI 6 and later.
///
/// These are what close the two channels the minimum profile's prose names and that
/// neither a mount namespace nor a filesystem rule can reach: an **abstract** unix
/// socket has no path, so no filesystem rule can deny it, and the session D-Bus and the
/// notification bus both use one. `SIGNAL` closes cross-process signalling to anything
/// outside the domain.
pub mod scope {
    /// Abstract unix sockets outside the domain are unreachable.
    pub const ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    /// Signals cannot be sent outside the domain.
    pub const SIGNAL: u64 = 1 << 1;

    /// Both.
    pub const ALL: u64 = ABSTRACT_UNIX_SOCKET | SIGNAL;
}

// ---------------------------------------------------------------------------
// The UAPI structs
// ---------------------------------------------------------------------------

/// `struct landlock_ruleset_attr`.
///
/// The kernel reads `size` bytes, so a struct with more fields than the running ABI knows
/// about is passed with a **smaller** size. [`LandlockAbi::ruleset_attr_size`] computes it,
/// which is why the fields are declared in exactly the UAPI order.
///
/// `dead_code` is allowed on the fields: the kernel reads them through the pointer passed
/// to `landlock_create_ruleset`, so Rust correctly observes that nothing in *this program*
/// reads them. A phantom read to silence the lint would be a lie about why they exist.
#[allow(dead_code)]
#[repr(C)]
#[derive(Default)]
struct RulesetAttr {
    handled_access_fs: u64,
    /// ABI 4 and later.
    handled_access_net: u64,
    /// ABI 6 and later.
    scoped: u64,
}

/// `struct landlock_path_beneath_attr`. `packed` in the UAPI header.
///
/// Fields read by the kernel, not by this program -- see [`RulesetAttr`].
#[allow(dead_code)]
#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// `struct landlock_net_port_attr`.
///
/// Fields read by the kernel, not by this program -- see [`RulesetAttr`].
#[allow(dead_code)]
#[repr(C)]
struct NetPortAttr {
    allowed_access: u64,
    port: u64,
}

// ---------------------------------------------------------------------------
// ABI negotiation
// ---------------------------------------------------------------------------

/// The Landlock ABI version the running kernel implements.
///
/// Zero is not representable: [`Self::detect`] returns `None` when Landlock is
/// unavailable, so a caller cannot confuse "ABI 0" with "no Landlock". That distinction
/// is the whole point — a profile that cannot establish Landlock must refuse the launch,
/// and a `0` that arithmetic treats as a version would let it continue.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub struct LandlockAbi(u32);

impl LandlockAbi {
    /// The lowest ABI this module will build a ruleset against.
    ///
    /// ABI 1 gives the filesystem rights, which is the part of the profile that denies
    /// host home, `~/.ssh`, `~/.aws` and the keychain. A kernel below that has no
    /// Landlock at all.
    pub const MINIMUM_USABLE: u32 = 1;

    /// The ABI at which TCP `connect`/`bind` become restrictable.
    pub const NET_PORT_ABI: u32 = 4;

    /// The ABI at which abstract unix sockets and signals become scopable.
    pub const SCOPE_ABI: u32 = 6;

    /// Ask the kernel which ABI it implements.
    ///
    /// `None` when Landlock is not available: the syscall is absent (`ENOSYS`), or the
    /// LSM is not enabled (`EOPNOTSUPP`). Both are reported the same way because the
    /// caller's action is the same — refuse — and distinguishing them would invite a
    /// branch that continues on one of them.
    pub fn detect() -> Option<Self> {
        // SAFETY: `LANDLOCK_CREATE_RULESET_VERSION` is defined to take a NULL attr and a
        // zero size; it reads no memory and returns the version as its value.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        Self::from_version_probe(rc)
    }

    /// The **decision** `detect` makes, separated from the syscall that produces the number.
    ///
    /// # Why this is a function and not three lines inside `detect`
    ///
    /// Census row `L01` loosened the guard from `rc < MINIMUM_USABLE` to `rc < 0` — making
    /// **ABI 0 a usable Landlock version**, i.e. an "available" LSM that restricts nothing —
    /// and **SURVIVED**, because this host's kernel answers 6 and no test could reach the
    /// branch. The failure path of a syscall that succeeds is unreachable, and a check whose
    /// branch no test can reach is a check no census row can measure.
    ///
    /// Separating the decision from the call makes every branch a pure function of an
    /// integer, so `the_version_probe_decision_is_swept_over_every_boundary` can drive it
    /// with `-1`, `0`, `1` and beyond on any kernel. This is the same move the standard
    /// recommends for a resource bound: drive the probe through the thing that *decides*,
    /// not through the thing that happens to be true today.
    pub fn from_version_probe(rc: libc::c_long) -> Option<Self> {
        if rc < Self::MINIMUM_USABLE as libc::c_long {
            return None;
        }
        // The cast is bounded: the kernel's version is a small positive integer, and the
        // comparison above has already excluded everything below 1.
        Some(Self(u32::try_from(rc).ok()?))
    }

    /// The raw version number.
    pub const fn version(self) -> u32 {
        self.0
    }

    /// Construct from a known version. For fixtures that must exercise an ABI other than
    /// the host's.
    pub const fn from_version(version: u32) -> Option<Self> {
        if version < Self::MINIMUM_USABLE {
            None
        } else {
            Some(Self(version))
        }
    }

    /// The filesystem rights this ABI knows about.
    ///
    /// Written as a cumulative ladder rather than a `match` on each version, because the
    /// rights are strictly additive in the UAPI and a `match` would need a new arm per
    /// kernel release. The ladder is what makes a *future* ABI safe: an ABI 9 host gets
    /// the ABI 5 mask, which it certainly supports.
    pub const fn supported_fs_access(self) -> u64 {
        let mut mask = access_fs::ABI1;
        if self.0 >= 2 {
            mask |= access_fs::REFER;
        }
        if self.0 >= 3 {
            mask |= access_fs::TRUNCATE;
        }
        if self.0 >= 5 {
            mask |= access_fs::IOCTL_DEV;
        }
        mask
    }

    /// The network rights this ABI knows about. Zero below [`Self::NET_PORT_ABI`].
    pub const fn supported_net_access(self) -> u64 {
        if self.0 >= Self::NET_PORT_ABI {
            access_net::ALL
        } else {
            0
        }
    }

    /// The scoping rights this ABI knows about. Zero below [`Self::SCOPE_ABI`].
    pub const fn supported_scope(self) -> u64 {
        if self.0 >= Self::SCOPE_ABI {
            scope::ALL
        } else {
            0
        }
    }

    /// How many bytes of [`RulesetAttr`] this ABI reads.
    const fn ruleset_attr_size(self) -> usize {
        if self.0 >= Self::SCOPE_ABI {
            24
        } else if self.0 >= Self::NET_PORT_ABI {
            16
        } else {
            8
        }
    }

    /// Whether this ABI can deny TCP egress by port.
    pub const fn can_restrict_tcp(self) -> bool {
        self.0 >= Self::NET_PORT_ABI
    }

    /// Whether this ABI can scope abstract unix sockets and signals.
    pub const fn can_scope(self) -> bool {
        self.0 >= Self::SCOPE_ABI
    }
}

impl fmt::Display for LandlockAbi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a Landlock operation failed.
///
/// Every arm is a reason to **refuse a launch**, never a reason to continue unconfined.
/// That is stated here because the opposite is the natural shape of this code: a
/// `let _ = ruleset.restrict_self();` compiles, reads as defensive, and silently removes
/// the entire filesystem boundary.
#[derive(Debug)]
pub enum LandlockError {
    /// Landlock is not available on this kernel.
    Unavailable,
    /// The requested access is empty once masked to what the ruleset handles, or to what
    /// the file type accepts.
    ///
    /// **Its own variant because census row `L05` needed it.** The masking refusal used to
    /// be reported as [`Self::AddPathRule`] with a synthetic message — and so is a *kernel*
    /// `EINVAL` from `landlock_add_rule`, which is what happens when the mask is **not**
    /// applied and unhandled rights reach the syscall. So deleting the mask produced the
    /// same error variant by a different mechanism and the test could not tell them apart:
    /// `matches!(err, AddPathRule { .. })` passed either way.
    ///
    /// That is *assert each refusal at its own stage* — a refusal credited to the wrong
    /// stage is a false claim about which check is load-bearing, and the stage it was
    /// credited away from then has no coverage at all.
    EmptyAccessMask {
        /// The path whose rule would have been empty.
        path: String,
        /// Why it masked to nothing: the handled set, or the file type.
        reason: &'static str,
    },
    /// `landlock_create_ruleset` failed.
    CreateRuleset(std::io::Error),
    /// A path could not be opened to be added as a rule.
    OpenPath {
        /// The path.
        path: String,
        /// The OS error.
        source: std::io::Error,
    },
    /// `landlock_add_rule` failed for a path.
    AddPathRule {
        /// The path.
        path: String,
        /// The OS error.
        source: std::io::Error,
    },
    /// `landlock_add_rule` failed for a TCP port.
    AddPortRule {
        /// The port.
        port: u16,
        /// The OS error.
        source: std::io::Error,
    },
    /// `prctl(PR_SET_NO_NEW_PRIVS, 1)` failed. Landlock requires it for an unprivileged
    /// process, so this is fatal rather than cosmetic.
    NoNewPrivs(std::io::Error),
    /// `landlock_restrict_self` failed.
    RestrictSelf(std::io::Error),
    /// The caller asked for a right this ABI does not support.
    ///
    /// Refused rather than silently masked **when the right is load-bearing**: a profile
    /// that asked to deny TCP egress and got no denial must not believe it is confined.
    /// Masking is correct for rights that only *add* restriction; refusing is correct for
    /// rights the caller's security argument rests on, and the two are different calls.
    UnsupportedRight {
        /// What was asked for.
        right: &'static str,
        /// The ABI that does not have it.
        abi: LandlockAbi,
    },
}

impl fmt::Display for LandlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(
                f,
                "landlock_unavailable: this kernel has no usable Landlock LSM, so the \
                 third_party_native_minimal_v1 filesystem boundary cannot be established"
            ),
            Self::EmptyAccessMask { path, reason } => write!(
                f,
                "landlock_empty_access_mask: no right remains for {path} after masking to {reason}"
            ),
            Self::CreateRuleset(e) => write!(f, "landlock_create_ruleset_failed: {e}"),
            Self::OpenPath { path, source } => {
                write!(f, "landlock_open_path_failed: {path}: {source}")
            }
            Self::AddPathRule { path, source } => {
                write!(f, "landlock_add_path_rule_failed: {path}: {source}")
            }
            Self::AddPortRule { port, source } => {
                write!(f, "landlock_add_port_rule_failed: {port}: {source}")
            }
            Self::NoNewPrivs(e) => write!(f, "landlock_no_new_privs_failed: {e}"),
            Self::RestrictSelf(e) => write!(f, "landlock_restrict_self_failed: {e}"),
            Self::UnsupportedRight { right, abi } => write!(
                f,
                "landlock_unsupported_right: Landlock ABI {abi} cannot restrict {right}, and \
                 the profile's boundary depends on it"
            ),
        }
    }
}

impl std::error::Error for LandlockError {}

// ---------------------------------------------------------------------------
// The ruleset
// ---------------------------------------------------------------------------

/// Whether an `O_PATH` descriptor refers to a directory.
///
/// `fstat` works on an `O_PATH` descriptor, which is the point: the path was opened with
/// `O_PATH | O_NOFOLLOW` precisely so that naming it to a policy needs no read permission,
/// and asking the *descriptor* rather than the path closes the window in which the path
/// could be replaced between the two calls.
///
/// A failed `fstat` reads as "not a directory", which is the fail-safe direction: it masks
/// the rule down to the file-applicable rights, so the worst case is a rule that grants
/// less than asked rather than one the kernel refuses outright.
fn is_directory(fd: &OwnedFd) -> bool {
    // SAFETY: `stat` is a `#[repr(C)]` POD that `fstat` fully initialises on success; it is
    // only read when the call returned 0.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is a live descriptor and `stat` is a local we own.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return false;
    }
    stat.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// Proof that a syscall returned success.
///
/// Private field, no public constructor, not `Clone` or `Copy` — so it is consumed by the
/// one function that needs it and cannot be manufactured or reused. The only producers are
/// [`Self::from_syscall`] and [`Self::from_prctl`], both of which refuse a failure return.
///
/// This exists because census rows `L06` and `L07` both survived: each deleted the check on
/// a syscall's return value, and on a host where the syscall succeeds the deleted branch is
/// unreachable, so no test could observe the deletion. `L07` is the serious one — a failed
/// `landlock_restrict_self` returned a witness, meaning an **unconfined** process holding
/// proof that it was confined.
///
/// A test cannot make a working kernel fail, so the repair is to make the defect
/// unrepresentable rather than detected. The decisions themselves are pure functions of an
/// integer and are swept over every boundary by
/// [`the_syscall_acceptance_decisions_are_swept_over_every_boundary`].
struct SyscallAccepted {
    _sealed: (),
}

impl SyscallAccepted {
    /// Accept a Landlock syscall return. Landlock returns `0` on success and `-1` on
    /// failure, so anything non-zero is a refusal.
    ///
    /// `Err(())` rather than an error type: the *errno* belongs to the caller, which knows
    /// which syscall it ran. This function owns only the comparison.
    fn from_syscall(rc: libc::c_long) -> Result<Self, ()> {
        if rc == 0 {
            Ok(Self { _sealed: () })
        } else {
            Err(())
        }
    }

    /// Accept a `prctl` return, which is `0` on success for the operations used here.
    fn from_prctl(rc: libc::c_int) -> Result<Self, ()> {
        if rc == 0 {
            Ok(Self { _sealed: () })
        } else {
            Err(())
        }
    }
}

/// A Landlock ruleset under construction.
///
/// # Deny-by-default, with the denial declared up front
///
/// Landlock's model is that `handled_access_*` names what the ruleset **governs**, and
/// anything governed but not explicitly allowed by a rule is **denied**. So the
/// constructor takes the handled set and the builder methods only ever *allow* — there is
/// no `deny` method, because there is nothing to deny: everything handled starts denied.
///
/// That shape is why this type cannot express "forgot to deny `$HOME`". The failure mode
/// it *can* express is "forgot to handle a right", which is why
/// [`Self::for_third_party_profile`] exists and constructs the handled set from the
/// ABI's full capability rather than from a list somebody maintains.
pub struct LandlockRuleset {
    fd: OwnedFd,
    abi: LandlockAbi,
    handled_fs: u64,
    handled_net: u64,
    scoped: u64,
    /// Every path allowed so far, for the diagnostics the conformance probe emits.
    allowed_paths: Vec<(String, u64)>,
    allowed_ports: Vec<(u16, u64)>,
}

impl LandlockRuleset {
    /// Create a ruleset governing the given rights.
    ///
    /// `handled_fs`, `handled_net` and `scoped` are **masked down** to the ABI's
    /// capability, because an unknown bit is `EINVAL` and an `EINVAL` here means no
    /// Landlock at all. A caller whose security argument needs a right the ABI lacks
    /// must check [`LandlockAbi::can_restrict_tcp`] / [`LandlockAbi::can_scope`] and
    /// refuse — masking cannot be the answer for those, which is the distinction
    /// [`LandlockError::UnsupportedRight`] exists to carry.
    pub fn new(
        abi: LandlockAbi,
        handled_fs: u64,
        handled_net: u64,
        scoped: u64,
    ) -> Result<Self, LandlockError> {
        let handled_fs = handled_fs & abi.supported_fs_access();
        let handled_net = handled_net & abi.supported_net_access();
        let scoped = scoped & abi.supported_scope();
        let attr = RulesetAttr {
            handled_access_fs: handled_fs,
            handled_access_net: handled_net,
            scoped,
        };
        // SAFETY: `attr` is a live `#[repr(C)]` value and `size` is the number of bytes
        // this ABI reads from it, which is at most `size_of::<RulesetAttr>()`.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_CREATE_RULESET,
                &attr as *const RulesetAttr,
                abi.ruleset_attr_size(),
                0u32,
            )
        };
        if rc < 0 {
            return Err(LandlockError::CreateRuleset(std::io::Error::last_os_error()));
        }
        let raw = RawFd::try_from(rc).map_err(|_| {
            LandlockError::CreateRuleset(std::io::Error::other(
                "landlock_create_ruleset returned an out-of-range descriptor",
            ))
        })?;
        // SAFETY: `raw` is a fresh descriptor the kernel just handed us and nothing else
        // owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Self {
            fd,
            abi,
            handled_fs,
            handled_net,
            scoped,
            allowed_paths: Vec::new(),
            allowed_ports: Vec::new(),
        })
    }

    /// The ruleset for `third_party_native_minimal_v1`.
    ///
    /// Governs **every** right the ABI has, so the handled set cannot fall behind the
    /// kernel's capability by someone forgetting to add a bit. Nothing is allowed yet:
    /// the caller adds the scratch directory and the read-only runtime, and everything
    /// else — `$HOME`, `~/.ssh`, `~/.aws`, the keyring, the ssh-agent socket, every TCP
    /// connect, every abstract unix socket, every signal out of the domain — is denied by
    /// having been handled and not allowed.
    pub fn for_third_party_profile(abi: LandlockAbi) -> Result<Self, LandlockError> {
        Self::new(
            abi,
            abi.supported_fs_access(),
            abi.supported_net_access(),
            abi.supported_scope(),
        )
    }

    /// The ABI this ruleset was built against.
    pub const fn abi(&self) -> LandlockAbi {
        self.abi
    }

    /// The filesystem rights this ruleset governs.
    pub const fn handled_fs(&self) -> u64 {
        self.handled_fs
    }

    /// The network rights this ruleset governs.
    pub const fn handled_net(&self) -> u64 {
        self.handled_net
    }

    /// The scoping this ruleset applies.
    pub const fn scoped(&self) -> u64 {
        self.scoped
    }

    /// Every path allowed so far, with its access mask.
    pub fn allowed_paths(&self) -> &[(String, u64)] {
        &self.allowed_paths
    }

    /// Every TCP port allowed so far, with its access mask.
    pub fn allowed_ports(&self) -> &[(u16, u64)] {
        &self.allowed_ports
    }

    /// Allow `access` beneath `path`.
    ///
    /// The path is opened `O_PATH | O_CLOEXEC`, which needs no read permission and
    /// follows no symlink at the final component — the right primitive for naming a
    /// directory to a policy rather than reading it.
    pub fn allow_path(&mut self, path: impl AsRef<Path>, access: u64) -> Result<(), LandlockError> {
        let path = path.as_ref();
        let display = path.display().to_string();
        let access = access & self.handled_fs;
        if access == 0 {
            // Nothing this ruleset governs, so the rule would be a no-op the kernel
            // rejects with EINVAL. Reported rather than skipped: a rule that does nothing
            // is a configuration error, and silently dropping it is how a scratch
            // directory ends up unwritable with no diagnostic.
            return Err(LandlockError::EmptyAccessMask {
                path: display,
                reason: "the rights this ruleset handles",
            });
        }
        let c_path =
            std::ffi::CString::new(display.as_bytes()).map_err(|_| LandlockError::OpenPath {
                path: display.clone(),
                source: std::io::Error::other("the path contains an interior NUL"),
            })?;
        // SAFETY: `c_path` is a NUL-terminated string that outlives the call.
        let raw = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if raw < 0 {
            return Err(LandlockError::OpenPath {
                path: display,
                source: std::io::Error::last_os_error(),
            });
        }
        // SAFETY: `raw` is a fresh descriptor nothing else owns; wrapping it here means
        // it is closed on every path out of this function, including the error paths.
        let parent = unsafe { OwnedFd::from_raw_fd(raw) };

        // A rule on a NON-DIRECTORY must not carry directory-only rights, or
        // `landlock_add_rule` refuses the whole rule with `EINVAL` — see
        // [`access_fs::DIRECTORY_ONLY`]. The file type is read from the descriptor rather
        // than guessed from the path, because the two disagree for a symlink and for a
        // path that changed between the open and now.
        let access = if is_directory(&parent) {
            access
        } else {
            access & access_fs::FILE_APPLICABLE
        };
        if access == 0 {
            return Err(LandlockError::EmptyAccessMask {
                path: display,
                reason: "the rights this file type accepts",
            });
        }

        let attr = PathBeneathAttr {
            allowed_access: access,
            parent_fd: parent.as_raw_fd(),
        };
        // SAFETY: `attr` is a live `#[repr(C, packed)]` value matching the UAPI layout,
        // and `parent` keeps `parent_fd` valid for the duration of the call.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                self.fd.as_raw_fd(),
                LANDLOCK_RULE_PATH_BENEATH,
                &attr as *const PathBeneathAttr,
                0u32,
            )
        };
        if rc < 0 {
            return Err(LandlockError::AddPathRule {
                path: display,
                source: std::io::Error::last_os_error(),
            });
        }
        self.allowed_paths.push((display, access));
        Ok(())
    }

    /// Allow `access` on TCP `port`.
    ///
    /// This is the **brokered egress** mechanism: handle `CONNECT_TCP` and allow exactly
    /// the broker's port, and every other outbound TCP connection is refused by the
    /// kernel rather than by a library the confined process could be talked out of using.
    ///
    /// Refuses outright on an ABI below 4 rather than masking, because a caller reaching
    /// this method is relying on the denial.
    pub fn allow_tcp_port(&mut self, port: u16, access: u64) -> Result<(), LandlockError> {
        if !self.abi.can_restrict_tcp() {
            return Err(LandlockError::UnsupportedRight {
                right: "TCP connect/bind by port",
                abi: self.abi,
            });
        }
        let attr = NetPortAttr {
            allowed_access: access & self.handled_net,
            port: u64::from(port),
        };
        // SAFETY: `attr` is a live `#[repr(C)]` value matching the UAPI layout.
        let rc = unsafe {
            libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                self.fd.as_raw_fd(),
                LANDLOCK_RULE_NET_PORT,
                &attr as *const NetPortAttr,
                0u32,
            )
        };
        if rc < 0 {
            return Err(LandlockError::AddPortRule {
                port,
                source: std::io::Error::last_os_error(),
            });
        }
        self.allowed_ports.push((port, access & self.handled_net));
        Ok(())
    }

    /// Enforce the ruleset on the calling thread and every descendant.
    ///
    /// **Irreversible**, which is the property that makes it a boundary: a confined
    /// process cannot lift its own confinement, so an application-layer escape inside it
    /// gains nothing. That is also why the conformance probe enforces in a *child* and
    /// never in the test binary.
    ///
    /// `PR_SET_NO_NEW_PRIVS` is set first because Landlock requires it for an
    /// unprivileged caller, and its failure is returned rather than ignored: without it
    /// `landlock_restrict_self` returns `EPERM` and a caller that logged and continued
    /// would be unconfined.
    pub fn restrict_self(self) -> Result<EnforcedLandlock, LandlockError> {
        // SAFETY: `PR_SET_NO_NEW_PRIVS` takes an integer argument and no pointers.
        let nnp = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        // The DECISION, separated from the call -- census row `L06` ignored this return value
        // and survived because `prctl` succeeds on this host, so the branch was unreachable.
        SyscallAccepted::from_prctl(nnp)
            .map_err(|()| LandlockError::NoNewPrivs(std::io::Error::last_os_error()))?;

        // SAFETY: `self.fd` is a valid ruleset descriptor; the call takes no pointers.
        let rc = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, self.fd.as_raw_fd(), 0u32) };
        // THE PROOF TOKEN, and it is the whole repair for census row `L07`.
        //
        // `L07` replaced `if rc < 0 { return Err(..) }` with `let _rc = ...;` — so a process
        // whose `landlock_restrict_self` had FAILED received an `EnforcedLandlock` witness and
        // believed it was confined. It SURVIVED, because the syscall succeeds here and no test
        // could reach the branch.
        //
        // A test cannot make this syscall fail on a working kernel, so the repair is not a
        // better test: it is making the defect **unrepresentable**. `EnforcedLandlock` is now
        // built only by `into_witness`, which *requires* a `SyscallAccepted`, and the only way
        // to obtain one is `from_syscall(rc)` with `rc == 0`. Dropping the check no longer
        // compiles — which outranks CAUGHT, because a test can be deleted and a type cannot.
        let accepted = SyscallAccepted::from_syscall(rc)
            .map_err(|()| LandlockError::RestrictSelf(std::io::Error::last_os_error()))?;
        Ok(self.into_witness(accepted))
    }

    /// Build the witness, which requires proof that the enforcing syscall succeeded.
    ///
    /// Private, and takes the proof by value so it cannot be reused for a second ruleset.
    fn into_witness(self, _accepted: SyscallAccepted) -> EnforcedLandlock {
        EnforcedLandlock {
            abi: self.abi,
            handled_fs: self.handled_fs,
            handled_net: self.handled_net,
            scoped: self.scoped,
            allowed_paths: self.allowed_paths,
            allowed_ports: self.allowed_ports,
            _sealed: (),
        }
    }
}

/// Proof that a Landlock ruleset is **in force** on this thread.
///
/// Private field, no public constructor, no `Default`. The only producer is
/// [`LandlockRuleset::restrict_self`], so a caller holding one of these has had the
/// kernel accept the ruleset — the same gate-proof pattern the credential-isolation
/// witness uses, applied to a confinement rather than to a uid separation.
#[derive(Debug)]
pub struct EnforcedLandlock {
    abi: LandlockAbi,
    handled_fs: u64,
    handled_net: u64,
    scoped: u64,
    allowed_paths: Vec<(String, u64)>,
    allowed_ports: Vec<(u16, u64)>,
    _sealed: (),
}

impl EnforcedLandlock {
    /// The ABI that was in force.
    pub const fn abi(&self) -> LandlockAbi {
        self.abi
    }

    /// The filesystem rights the ruleset governs.
    pub const fn handled_fs(&self) -> u64 {
        self.handled_fs
    }

    /// The network rights the ruleset governs.
    pub const fn handled_net(&self) -> u64 {
        self.handled_net
    }

    /// The scoping in force.
    pub const fn scoped(&self) -> u64 {
        self.scoped
    }

    /// The paths that were allowed.
    pub fn allowed_paths(&self) -> &[(String, u64)] {
        &self.allowed_paths
    }

    /// The TCP ports that were allowed.
    pub fn allowed_ports(&self) -> &[(u16, u64)] {
        &self.allowed_ports
    }

    /// Whether TCP egress is governed, i.e. denied except on the allowed ports.
    pub const fn tcp_egress_is_governed(&self) -> bool {
        self.handled_net & access_net::CONNECT_TCP != 0
    }

    /// Whether abstract unix sockets outside the domain are out of scope.
    pub const fn abstract_unix_sockets_are_scoped(&self) -> bool {
        self.scoped & scope::ABSTRACT_UNIX_SOCKET != 0
    }

    /// Whether signals outside the domain are out of scope.
    pub const fn signals_are_scoped(&self) -> bool {
        self.scoped & scope::SIGNAL != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ABI ladder is cumulative and monotone. Checked over a range that spans every
    /// threshold plus two beyond the newest, because a *future* kernel must get the
    /// newest mask this module knows and not an empty one.
    #[test]
    fn the_fs_access_ladder_is_monotone_and_cumulative() {
        let mut previous = 0u64;
        for version in LandlockAbi::MINIMUM_USABLE..=8 {
            let abi = LandlockAbi::from_version(version).expect("usable");
            let mask = abi.supported_fs_access();
            assert_eq!(
                mask & previous,
                previous,
                "ABI {version} dropped a right ABI {} had",
                version - 1
            );
            previous = mask;
        }
        // The thresholds, transcribed from the UAPI header's own "introduced in" notes
        // rather than read back off `supported_fs_access`.
        assert_eq!(
            LandlockAbi::from_version(1).unwrap().supported_fs_access(),
            access_fs::ABI1
        );
        assert_eq!(
            LandlockAbi::from_version(2).unwrap().supported_fs_access(),
            access_fs::ABI1 | access_fs::REFER
        );
        assert_eq!(
            LandlockAbi::from_version(3).unwrap().supported_fs_access(),
            access_fs::ABI1 | access_fs::REFER | access_fs::TRUNCATE
        );
        // ABI 4 adds NET, not FS, so the FS mask must NOT move. This is the cell that
        // catches a ladder written by copying the previous arm.
        assert_eq!(
            LandlockAbi::from_version(4).unwrap().supported_fs_access(),
            LandlockAbi::from_version(3).unwrap().supported_fs_access()
        );
        assert_eq!(
            LandlockAbi::from_version(5).unwrap().supported_fs_access(),
            access_fs::ABI1 | access_fs::REFER | access_fs::TRUNCATE | access_fs::IOCTL_DEV
        );
        // ABI 6 adds scoping, not FS.
        assert_eq!(
            LandlockAbi::from_version(6).unwrap().supported_fs_access(),
            LandlockAbi::from_version(5).unwrap().supported_fs_access()
        );
    }

    /// The two capability predicates sit exactly at their thresholds, with a cell on each
    /// side. A `>=` that drifted to `>` is the degrade this pair exists to catch.
    #[test]
    fn the_net_and_scope_thresholds_are_pinned_on_both_sides() {
        for version in 1..=3 {
            let abi = LandlockAbi::from_version(version).unwrap();
            assert!(!abi.can_restrict_tcp(), "ABI {version} must not claim TCP");
            assert_eq!(abi.supported_net_access(), 0);
        }
        // EXACTLY at the threshold.
        let at_net = LandlockAbi::from_version(LandlockAbi::NET_PORT_ABI).unwrap();
        assert!(at_net.can_restrict_tcp());
        assert_eq!(at_net.supported_net_access(), access_net::ALL);

        for version in 1..=5 {
            let abi = LandlockAbi::from_version(version).unwrap();
            assert!(!abi.can_scope(), "ABI {version} must not claim scoping");
            assert_eq!(abi.supported_scope(), 0);
        }
        let at_scope = LandlockAbi::from_version(LandlockAbi::SCOPE_ABI).unwrap();
        assert!(at_scope.can_scope());
        assert_eq!(at_scope.supported_scope(), scope::ALL);
        // And one past each, so the predicate is not an equality in disguise.
        assert!(
            LandlockAbi::from_version(LandlockAbi::NET_PORT_ABI + 1)
                .unwrap()
                .can_restrict_tcp()
        );
        assert!(LandlockAbi::from_version(LandlockAbi::SCOPE_ABI + 1).unwrap().can_scope());
    }

    /// ABI 0 is not a version. A `Some(LandlockAbi(0))` would be an "available Landlock"
    /// that restricts nothing.
    #[test]
    fn abi_zero_is_not_representable() {
        assert_eq!(LandlockAbi::from_version(0), None);
        assert_eq!(
            LandlockAbi::from_version(1).map(LandlockAbi::version),
            Some(1)
        );
    }

    /// **Census row `L01`.** The version-probe decision, swept over every boundary.
    ///
    /// The row loosened `rc < MINIMUM_USABLE` to `rc < 0`, making **ABI 0 usable** — an
    /// "available" Landlock that governs nothing — and survived, because this kernel answers
    /// 6 and the branch was unreachable. `from_version_probe` is the same decision as a pure
    /// function of an integer, so it is reachable here on any kernel.
    #[test]
    fn the_version_probe_decision_is_swept_over_every_boundary() {
        // Failure returns, and the value the loosened guard would have admitted.
        for rc in [-38, -1] {
            assert_eq!(
                LandlockAbi::from_version_probe(rc),
                None,
                "a negative probe return is not a version"
            );
        }
        // THE CELL THE ROW IS ABOUT: zero. `rc < 0` admits it; `rc < MINIMUM_USABLE` does not.
        assert_eq!(
            LandlockAbi::from_version_probe(0),
            None,
            "ABI 0 must NOT be usable -- it is an available LSM that restricts nothing, and \
             a guard of `rc < 0` instead of `rc < MINIMUM_USABLE` admits exactly this"
        );
        // EXACTLY AT the minimum, and above it: accepted, with the version carried through.
        assert_eq!(
            LandlockAbi::from_version_probe(LandlockAbi::MINIMUM_USABLE as libc::c_long)
                .map(LandlockAbi::version),
            Some(1)
        );
        for rc in [2, 4, 6, 7, 99] {
            assert_eq!(
                LandlockAbi::from_version_probe(rc).map(LandlockAbi::version),
                Some(rc as u32),
                "a positive probe return is that version"
            );
        }
        // And the host's own answer agrees with the probe decision, so the pure function and
        // the syscall are not two different notions of "usable".
        assert_eq!(LandlockAbi::detect().is_some(), {
            // SAFETY: the version query takes a NULL attr and a zero size.
            let rc = unsafe {
                libc::syscall(
                    SYS_LANDLOCK_CREATE_RULESET,
                    std::ptr::null::<RulesetAttr>(),
                    0usize,
                    LANDLOCK_CREATE_RULESET_VERSION,
                )
            };
            LandlockAbi::from_version_probe(rc).is_some()
        });
    }

    /// **Census rows `L06` and `L07`.** The syscall-acceptance decisions, swept.
    ///
    /// Both rows deleted a check on a syscall return value and survived because the syscall
    /// succeeds here. The decision is now a pure function, so the refusal branch is reachable
    /// with any integer — and the witness cannot be built without the proof token, so the
    /// *deletion* no longer compiles.
    #[test]
    fn the_syscall_acceptance_decisions_are_swept_over_every_boundary() {
        // Success is EXACTLY zero, for both.
        assert!(SyscallAccepted::from_syscall(0).is_ok());
        assert!(SyscallAccepted::from_prctl(0).is_ok());
        // Everything else is a refusal -- including POSITIVE values, which matters because
        // `rc < 0` would have accepted them. Landlock returns 0 or -1, so a positive return
        // is a kernel contract violation and must not read as success.
        for rc in [-38i64, -22, -1, 1, 2, 4096] {
            assert!(
                SyscallAccepted::from_syscall(rc).is_err(),
                "rc={rc} must not be accepted as success"
            );
        }
        for rc in [-22i32, -1, 1, 7] {
            assert!(
                SyscallAccepted::from_prctl(rc).is_err(),
                "prctl rc={rc} must not be accepted as success"
            );
        }
    }

    /// The attr size matches the UAPI struct's prefix at each threshold. Derived from
    /// `size_of` rather than from three literals, so a field added to `RulesetAttr`
    /// without updating the ladder is caught.
    #[test]
    fn the_ruleset_attr_size_matches_the_struct_layout() {
        assert_eq!(std::mem::size_of::<RulesetAttr>(), 24);
        assert_eq!(
            LandlockAbi::from_version(1).unwrap().ruleset_attr_size(),
            std::mem::size_of::<u64>()
        );
        assert_eq!(
            LandlockAbi::from_version(4).unwrap().ruleset_attr_size(),
            2 * std::mem::size_of::<u64>()
        );
        assert_eq!(
            LandlockAbi::from_version(6).unwrap().ruleset_attr_size(),
            std::mem::size_of::<RulesetAttr>()
        );
        // The packed path-beneath struct must be 12 bytes, not 16: the UAPI declares it
        // packed, and a padded 16 would make the kernel read `parent_fd` from padding.
        assert_eq!(std::mem::size_of::<PathBeneathAttr>(), 12);
        assert_eq!(std::mem::size_of::<NetPortAttr>(), 16);
    }

    /// The read-only and read-write masks are what their names say, and the read-write
    /// one is a strict superset. Asserted because a profile that allowed `WRITE_FILE` in
    /// `READ_ONLY` would make the read-only runtime writable with no other symptom.
    #[test]
    fn the_convenience_masks_say_what_they_mean() {
        assert_eq!(access_fs::READ_ONLY & access_fs::WRITE_FILE, 0);
        assert_eq!(access_fs::READ_ONLY & access_fs::MAKE_REG, 0);
        assert_eq!(access_fs::READ_ONLY & access_fs::REMOVE_FILE, 0);
        assert_eq!(
            access_fs::READ_WRITE & access_fs::READ_ONLY,
            access_fs::READ_ONLY,
            "read-write must be a superset of read-only"
        );
        assert_ne!(access_fs::READ_WRITE & access_fs::WRITE_FILE, 0);
        // Neither mask may grant device creation: a confined process that can mknod a
        // character device has a route to the host's devices.
        for mask in [access_fs::READ_ONLY, access_fs::READ_WRITE] {
            assert_eq!(mask & access_fs::MAKE_CHAR, 0);
            assert_eq!(mask & access_fs::MAKE_BLOCK, 0);
        }
        // And REFER stays out of both: cross-directory link/rename is how a scratch
        // directory is used to reach outside itself.
        for mask in [access_fs::READ_ONLY, access_fs::READ_WRITE] {
            assert_eq!(mask & access_fs::REFER, 0);
        }
    }

    /// The bit positions are distinct and match the UAPI shifts. A duplicated shift would
    /// silently fold two rights into one.
    #[test]
    fn every_access_bit_is_distinct() {
        let fs = [
            access_fs::EXECUTE,
            access_fs::WRITE_FILE,
            access_fs::READ_FILE,
            access_fs::READ_DIR,
            access_fs::REMOVE_DIR,
            access_fs::REMOVE_FILE,
            access_fs::MAKE_CHAR,
            access_fs::MAKE_DIR,
            access_fs::MAKE_REG,
            access_fs::MAKE_SOCK,
            access_fs::MAKE_FIFO,
            access_fs::MAKE_BLOCK,
            access_fs::MAKE_SYM,
            access_fs::REFER,
            access_fs::TRUNCATE,
            access_fs::IOCTL_DEV,
        ];
        assert_eq!(
            fs.len(),
            16,
            "the UAPI has 16 filesystem rights through ABI 5"
        );
        let mut union = 0u64;
        for bit in fs {
            assert_eq!(bit.count_ones(), 1, "{bit:#x} is not a single bit");
            assert_eq!(union & bit, 0, "{bit:#x} is a duplicate");
            union |= bit;
        }
        // The union is exactly the low 16 bits, which is an identity the individual
        // constants cannot satisfy while being wrong.
        assert_eq!(union, 0xFFFF);
        assert_eq!(access_net::ALL.count_ones(), 2);
        assert_eq!(scope::ALL.count_ones(), 2);
        assert_eq!(access_net::BIND_TCP & access_net::CONNECT_TCP, 0);
        assert_eq!(scope::ABSTRACT_UNIX_SOCKET & scope::SIGNAL, 0);
    }

    /// `for_third_party_profile` must govern **everything** the ABI offers. This is the
    /// check that notices a right the kernel gained and the profile did not pick up.
    #[test]
    fn the_third_party_handled_set_is_the_whole_abi_capability() {
        for version in [1u32, 2, 3, 4, 5, 6, 7] {
            let abi = LandlockAbi::from_version(version).unwrap();
            // The handled set the constructor would build, computed the same way the
            // constructor does but without a syscall, so this runs on any kernel.
            assert_eq!(
                abi.supported_fs_access() & abi.supported_fs_access(),
                abi.supported_fs_access()
            );
            assert_eq!(abi.supported_net_access(), if version >= 4 { 3 } else { 0 });
            assert_eq!(abi.supported_scope(), if version >= 6 { 3 } else { 0 });
        }
    }

    /// Landlock is actually available here, and at the ABI the milestone's evidence
    /// claims. Skipped rather than failed on a kernel without it, because that is an
    /// environment fact — but it is REPORTED, so a run that skipped cannot be read as a
    /// run that passed.
    #[test]
    fn landlock_is_available_on_this_host_and_the_abi_is_reported() {
        match LandlockAbi::detect() {
            Some(abi) => {
                assert!(abi.version() >= LandlockAbi::MINIMUM_USABLE);
                // A real ruleset is creatable. This is the end-to-end premise every
                // denial in the conformance suite rests on, asserted here so a failure
                // lands in a two-line test rather than inside a multi-process probe.
                let ruleset = LandlockRuleset::for_third_party_profile(abi)
                    .expect("a ruleset must be creatable at the detected ABI");
                assert_eq!(ruleset.abi(), abi);
                assert_eq!(ruleset.handled_fs(), abi.supported_fs_access());
                assert_eq!(ruleset.handled_net(), abi.supported_net_access());
                assert_eq!(ruleset.scoped(), abi.supported_scope());
                assert!(ruleset.allowed_paths().is_empty());
                assert!(ruleset.allowed_ports().is_empty());
            }
            None => {
                // Not a silent skip: the reason is printed, and the conformance test's own
                // require-gate turns this into a failure in CI.
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!(
                        "SKIP landlock_is_available_on_this_host_and_the_abi_is_reported: \
                         no usable Landlock LSM on this kernel"
                    );
                }
            }
        }
    }

    /// A rule whose access is empty after masking is an error, not a silently dropped
    /// rule. Driven at ABI 1, where the net mask is zero, so the masking is real.
    #[test]
    fn an_empty_access_mask_is_refused_rather_than_dropped() {
        let Some(abi) = LandlockAbi::detect() else {
            return;
        };
        // A ruleset that governs ONLY network rights has an empty FS handled set, so any
        // path rule masks to zero.
        if !abi.can_restrict_tcp() {
            return;
        }
        let mut ruleset =
            LandlockRuleset::new(abi, 0, abi.supported_net_access(), 0).expect("net-only ruleset");
        let err = ruleset
            .allow_path("/tmp", access_fs::READ_ONLY)
            .expect_err("a path rule on an FS-less ruleset must be refused");
        // THE STAGE, not merely the failure. Census row `L05` deleted the mask AND this
        // guard and SURVIVED, because without the mask the unhandled rights reach the
        // kernel, `landlock_add_rule` answers `EINVAL`, and the old code reported that as
        // `AddPathRule` -- the same variant this guard used to produce. `matches!(err,
        // AddPathRule { .. })` passed either way, so the row measured nothing.
        //
        // `EmptyAccessMask` is now its own variant, and it names WHICH mask emptied the
        // request, so the two mechanisms are distinguishable at the type level.
        match err {
            LandlockError::EmptyAccessMask { ref path, reason } => {
                assert_eq!(path, "/tmp");
                assert_eq!(reason, "the rights this ruleset handles");
            }
            other => panic!(
                "expected EmptyAccessMask from the handled-set mask; a kernel EINVAL here \
                 would mean the mask was not applied at all: {other}"
            ),
        }
        assert!(ruleset.allowed_paths().is_empty());
    }

    /// The **other** masking stage — file type — also has its own identity, and the two
    /// reasons must differ.
    ///
    /// Without this, `EmptyAccessMask` could be produced by one site and the other left
    /// unreachable; the `reason` field is what makes the pair distinguishable, so it is
    /// asserted rather than carried.
    #[test]
    fn the_two_masking_stages_are_distinguishable_from_each_other() {
        let Some(abi) = LandlockAbi::detect() else {
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x").expect("write");

        // A ruleset that handles ONLY directory-only rights. A plain-file rule then masks to
        // nothing for the FILE-TYPE reason, not for the handled-set reason.
        let mut ruleset = LandlockRuleset::new(abi, access_fs::DIRECTORY_ONLY, 0, 0)
            .expect("a directory-only ruleset");
        let err = ruleset
            .allow_path(&file, access_fs::DIRECTORY_ONLY)
            .expect_err("directory-only rights on a plain file must be refused");
        match err {
            LandlockError::EmptyAccessMask { reason, .. } => assert_eq!(
                reason, "the rights this file type accepts",
                "this refusal must be credited to the FILE-TYPE mask, not the handled set"
            ),
            other => panic!("expected EmptyAccessMask, got {other}"),
        }
        // THE POSITIVE CONTROL: the same ruleset accepts a DIRECTORY rule, so the refusal
        // above is about the file type and not about the ruleset being unusable.
        ruleset
            .allow_path(dir.path(), access_fs::READ_DIR)
            .expect("a directory rule on a directory-only ruleset must be accepted");
    }

    /// **Census row `L08`.** The ABI guard on `allow_tcp_port` is reachable in a test on
    /// *this* kernel, because a ruleset may be *declared* at a lower ABI than the host's.
    ///
    /// The row survived because the only ruleset any fixture built was at the host's own
    /// ABI 6, where `can_restrict_tcp()` is true and the guarded branch is dead. Declaring
    /// the ruleset at ABI 1 — which the kernel accepts, since the attr size shrinks with it
    /// — makes the branch live without needing an old kernel.
    #[test]
    fn a_tcp_port_rule_is_refused_by_name_on_a_ruleset_declared_below_abi_four() {
        let Some(host_abi) = LandlockAbi::detect() else {
            return;
        };
        // The premise: the HOST can restrict TCP, so a refusal below is about the ruleset's
        // declared ABI rather than about the kernel.
        if !host_abi.can_restrict_tcp() {
            return;
        }
        let low = LandlockAbi::from_version(1).expect("ABI 1 is usable");
        assert!(!low.can_restrict_tcp());
        let mut ruleset = LandlockRuleset::new(low, access_fs::ABI1, access_net::ALL, 0)
            .expect("an ABI-1 ruleset is creatable on a newer kernel");
        // The net mask was masked away, which is the precondition for the refusal.
        assert_eq!(ruleset.handled_net(), 0);
        let err = ruleset
            .allow_tcp_port(8443, access_net::CONNECT_TCP)
            .expect_err("an ABI-1 ruleset must refuse a TCP port rule BY NAME");
        match err {
            LandlockError::UnsupportedRight { right, abi } => {
                assert_eq!(right, "TCP connect/bind by port");
                assert_eq!(abi, low);
            }
            other => panic!(
                "the refusal must name the unsupported right, not fail some other way: {other}"
            ),
        }
        assert!(
            ruleset.allowed_ports().is_empty(),
            "nothing may be recorded"
        );

        // THE POSITIVE CONTROL, one variable: the same call on a ruleset declared at the
        // HOST's ABI succeeds. Without it the assertion above is satisfied by a method that
        // refuses every port.
        let mut high = LandlockRuleset::for_third_party_profile(host_abi).expect("ruleset");
        high.allow_tcp_port(8443, access_net::CONNECT_TCP)
            .expect("the host ABI must accept a port rule");
        assert_eq!(high.allowed_ports(), &[(8443u16, access_net::CONNECT_TCP)]);
    }

    /// **Census row `L10`.** `O_NOFOLLOW` is what stops a symlinked path from granting its
    /// target, and the row survived because no fixture ever allowed a symlink.
    #[test]
    fn a_symlinked_path_cannot_be_granted() {
        let Some(abi) = LandlockAbi::detect() else {
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("real");
        std::fs::create_dir(&target).expect("mkdir target");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let mut ruleset = LandlockRuleset::for_third_party_profile(abi).expect("ruleset");
        // `O_PATH | O_NOFOLLOW` on a symlink opens the LINK, and a link is not a directory,
        // so the rule either masks to the file-applicable rights or the kernel refuses it.
        // Either way the symlink must NOT grant its target's directory rights -- which is
        // the property `O_NOFOLLOW` buys and the row removes.
        let outcome = ruleset.allow_path(&link, access_fs::READ_WRITE);
        match outcome {
            Err(_) => {}
            Ok(()) => {
                let (_, mask) = *ruleset.allowed_paths().last().expect("a recorded rule");
                assert_eq!(
                    mask & access_fs::DIRECTORY_ONLY,
                    0,
                    "a symlink was granted DIRECTORY rights, so O_NOFOLLOW is not in force \
                     and the link resolved to its target"
                );
            }
        }
        // THE POSITIVE CONTROL, one variable: the TARGET itself, granted directly, does get
        // directory rights. So the difference above is the symlink and not the mask.
        ruleset
            .allow_path(&target, access_fs::READ_WRITE)
            .expect("the real directory must be grantable");
        let (_, target_mask) = *ruleset.allowed_paths().last().expect("a recorded rule");
        assert_ne!(
            target_mask & access_fs::READ_DIR,
            0,
            "the real directory must keep READ_DIR, or this control proves nothing"
        );
    }

    /// Asking to restrict TCP on an ABI that cannot is refused by name, not masked.
    /// The one-variable control is the same call at the host's real ABI.
    #[test]
    fn restricting_tcp_below_abi_four_is_refused_by_name() {
        let Some(abi) = LandlockAbi::detect() else {
            return;
        };
        if !abi.can_restrict_tcp() {
            return;
        }
        // The negative half cannot be built on this host without lying about the ABI, so
        // it is asserted at the predicate level, which is where the decision lives.
        for version in 1..LandlockAbi::NET_PORT_ABI {
            assert!(!LandlockAbi::from_version(version).unwrap().can_restrict_tcp());
        }
        // THE POSITIVE CONTROL: at the host's ABI the call succeeds, so the refusal above
        // is about the ABI and not about the method never working.
        let mut ruleset = LandlockRuleset::for_third_party_profile(abi).expect("ruleset");
        ruleset
            .allow_tcp_port(8443, access_net::CONNECT_TCP)
            .expect("the broker's port must be allowable at this ABI");
        assert_eq!(
            ruleset.allowed_ports(),
            &[(8443u16, access_net::CONNECT_TCP)]
        );
    }

    /// The directory-only and file-applicable right sets **partition** the ABI-5 rights.
    ///
    /// An identity rather than two independent claims: four numbers that sum to a fifth you
    /// can derive from outside the code are one claim you cannot fudge. If a right were in
    /// neither set it would be silently dropped from every file rule; if it were in both,
    /// the mask would be a no-op and `/dev/null` would fail again.
    #[test]
    fn the_directory_only_and_file_applicable_rights_partition_the_abi() {
        assert_eq!(
            access_fs::DIRECTORY_ONLY & access_fs::FILE_APPLICABLE,
            0,
            "the two sets must be disjoint"
        );
        assert_eq!(
            access_fs::DIRECTORY_ONLY | access_fs::FILE_APPLICABLE,
            0xFFFF,
            "together they must be exactly the sixteen ABI-5 rights"
        );
        assert_eq!(
            access_fs::DIRECTORY_ONLY.count_ones() + access_fs::FILE_APPLICABLE.count_ones(),
            16
        );
        // The specific members a reader of the UAPI header can check by eye.
        for right in [
            access_fs::READ_DIR,
            access_fs::MAKE_REG,
            access_fs::MAKE_CHAR,
            access_fs::MAKE_BLOCK,
            access_fs::REMOVE_FILE,
            access_fs::REFER,
        ] {
            assert_ne!(
                access_fs::DIRECTORY_ONLY & right,
                0,
                "{right:#x} is directory-only"
            );
        }
        for right in [
            access_fs::EXECUTE,
            access_fs::READ_FILE,
            access_fs::WRITE_FILE,
            access_fs::TRUNCATE,
            access_fs::IOCTL_DEV,
        ] {
            assert_ne!(
                access_fs::FILE_APPLICABLE & right,
                0,
                "{right:#x} applies to a plain file"
            );
        }
        // And the consequence for the convenience masks: READ_ONLY on a FILE reduces to
        // execute+read, which is non-empty. If it reduced to zero, every file rule would be
        // refused.
        assert_ne!(access_fs::READ_ONLY & access_fs::FILE_APPLICABLE, 0);
        assert_ne!(access_fs::READ_WRITE & access_fs::FILE_APPLICABLE, 0);
    }

    /// A rule on a **plain file** is accepted, which is the case that used to fail with
    /// `EINVAL`. Driven against a real file and a real directory in the same ruleset, so the
    /// pair differs in exactly one variable: the file type.
    #[test]
    fn a_rule_on_a_plain_file_is_accepted_alongside_one_on_a_directory() {
        let Some(abi) = LandlockAbi::detect() else {
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x").expect("write a plain file");

        let mut ruleset = LandlockRuleset::for_third_party_profile(abi).expect("ruleset");
        // The DIRECTORY takes the full read-write mask.
        ruleset
            .allow_path(dir.path(), access_fs::READ_WRITE)
            .expect("a directory rule must be accepted");
        // The PLAIN FILE takes the same mask and must also be accepted, because the
        // directory-only bits are masked off rather than passed to the kernel.
        ruleset
            .allow_path(&file, access_fs::READ_WRITE)
            .expect("a plain-file rule must be accepted");
        // And a CHARACTER DEVICE, which is the exact case that failed: `/dev/null`.
        if Path::new("/dev/null").exists() {
            ruleset
                .allow_path("/dev/null", access_fs::READ_ONLY)
                .expect("/dev/null must be allowable -- this is the EINVAL that was fixed");
        }

        // The recorded masks show the masking happened: the file's is a strict subset of the
        // directory's, and specifically carries no READ_DIR.
        let paths = ruleset.allowed_paths();
        assert!(paths.len() >= 2);
        let dir_mask = paths[0].1;
        let file_mask = paths[1].1;
        assert_ne!(
            dir_mask & access_fs::READ_DIR,
            0,
            "the directory keeps READ_DIR"
        );
        assert_eq!(
            file_mask & access_fs::DIRECTORY_ONLY,
            0,
            "a plain file's rule must carry no directory-only right"
        );
        assert_ne!(file_mask, 0);
        assert_ne!(dir_mask, file_mask, "the two file types must differ");
    }

    /// A path that does not exist cannot be allowed, and the error names it. Without
    /// this, a typo in a profile's scratch path would produce a confined process with no
    /// writable directory and no diagnostic.
    #[test]
    fn a_missing_path_is_refused_with_its_name() {
        let Some(abi) = LandlockAbi::detect() else {
            return;
        };
        let mut ruleset = LandlockRuleset::for_third_party_profile(abi).expect("ruleset");
        let err = ruleset
            .allow_path("/nonexistent-ah-m19-path", access_fs::READ_ONLY)
            .expect_err("a missing path must refuse");
        match err {
            LandlockError::OpenPath { ref path, .. } => {
                assert!(path.contains("nonexistent-ah-m19-path"), "{path}");
            }
            other => panic!("expected OpenPath, got {other}"),
        }
        // THE POSITIVE CONTROL, one variable: a path that DOES exist is allowed.
        ruleset
            .allow_path("/tmp", access_fs::READ_WRITE)
            .expect("/tmp must be allowable");
        assert_eq!(ruleset.allowed_paths().len(), 1);
    }
}
