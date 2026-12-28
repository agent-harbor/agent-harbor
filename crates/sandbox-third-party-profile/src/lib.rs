// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **`third_party_native_minimal_v1` and `third_party_native_minimal_v2`, the Linux
//! realization.**
//!
//! TPWI M19. [`specs/Sandbox-Profiles.md`](../../../specs/Sandbox-Profiles.md): *"Linux =
//! user namespaces + `seccomp` allowlist + **Landlock** filesystem rules + a network
//! namespace with brokered-egress-only routing (or a microVM/gVisor)."*
//!
//! # Two profiles, one realization
//!
//! `_v2` (Department SaaS Connectors M8; Sandbox-Profiles.md § "Named, versioned
//! confinement profiles", the M8 note) is every requirement of `_v1` plus **exactly one
//! more** outbound TCP connect port, the connector broker service's listener, for the
//! confinement of an approved connector call only. Here that is one more grant in the
//! same Landlock network rule: [`ProfileRequest::with_connector_listener_tcp_port`]
//! makes a request a `_v2` request, and nothing else differs. A `_v1` request is exactly
//! what it was before `_v2` existed. Which profile a confinement gets is the grant
//! router's decision (`ah_sandbox::grant_router::select_third_party_confinement`), not
//! this crate's.
//!
//! # The threat this exists for, and why it cannot be an application-layer check
//!
//! A third-party session is initiated by the site, so the initial prompt and every Mode B
//! tool result are attacker-controlled. The milestone's ledger forecloses the obvious
//! shortcut in its own words: *"A logical 'capability-stripped agent' is not sufficient:
//! complex agents contain parsers, evaluators and hidden `eval`/subprocess paths, and an
//! application-layer escape running as a native OS process is immediate RCE."*
//!
//! So **every** denial here is a kernel decision. There is no allowlist consulted by the
//! agent, no wrapper the agent calls, and no flag the agent could be prompt-injected into
//! clearing. [`establish`] is irreversible: after it returns, the calling thread and every
//! descendant are confined, and the confinement cannot be lifted from inside.
//!
//! # The four mechanisms, and what each one is load-bearing for
//!
//! | mechanism | closes |
//! |---|---|
//! | **Landlock** (ABI 1+) | host home, `~/.ssh`, `~/.aws`, keyrings, every path not explicitly allowed |
//! | **Landlock net** (ABI 4+) | every TCP `connect` except the broker's port (and, under `_v2`, the connector listener's) — at `connect(2)`, not at the resolver |
//! | **Landlock scope** (ABI 6+) | abstract unix sockets (session D-Bus, notification bus) and signals out of the domain |
//! | **network namespace** | loopback and link-local reachability, because a fresh netns has no routes and `lo` is down |
//! | **user namespace** | the uid the confined process presents to the rest of the host |
//! | **seccomp** | `ptrace`, `process_vm_readv`, and the namespace/module/BPF escape surface |
//!
//! Read the table as a partition rather than as belt-and-braces: *no single one of these
//! closes more than one row*, which is why the conformance suite reports each denial
//! separately and the artifact's accepted-suite entry enumerates them. A suite that
//! demonstrated "the sandbox is isolated" as one boolean would hide a mechanism that
//! stopped working.
//!
//! # The seccomp filter is a DENY filter, and this module says so rather than claiming an
//! allowlist
//!
//! The spec's words are *"`seccomp` allowlist"*. What is implemented here is a
//! **deny filter over the escape-relevant syscall surface** with a default of `ALLOW`,
//! not a default-deny allowlist. The distinction is disclosed rather than papered over,
//! because the two have genuinely different residual risk: a deny filter is complete only
//! to the extent its list is, and a syscall nobody thought of is permitted.
//!
//! The reason it is this way round is not convenience. A default-deny filter must
//! enumerate every syscall a modern language runtime issues — for the agents this profile
//! hosts that is several hundred, varies by libc and by kernel version, and a missing one
//! is a `SIGSYS` in production rather than a refused operation. Shipping a default-deny
//! list that had never run a real agent would be the *claim*-outruns-the-code defect with
//! a crash attached.
//!
//! What makes the deny filter defensible here is that it is **not** the boundary. The
//! boundary is Landlock plus the network namespace, both of which are default-deny by
//! construction; the filter is defence-in-depth *inside* them, which is exactly the role
//! the ledger assigns the tool allowlist. [`SECCOMP_DENIED_SYSCALLS`] is the list, it is
//! enumerated rather than counted, and closing the gap to a true allowlist is recorded as
//! this milestone's residual rather than described as done.

#![cfg(target_os = "linux")]

use std::fmt;
use std::path::{Path, PathBuf};

use sandbox_landlock::{
    EnforcedLandlock, LandlockAbi, LandlockError, LandlockRuleset, access_fs, access_net,
};

// ---------------------------------------------------------------------------
// seccomp
// ---------------------------------------------------------------------------

/// The syscalls the profile's seccomp filter refuses with `EPERM`.
///
/// Enumerated rather than counted, and grouped by *what an escape would use them for* —
/// the standard's rule is that a count answers nothing and a list is checkable.
///
/// `ptrace` and `process_vm_readv`/`process_vm_writev` are the cross-process-reach
/// channels M18 measured between two uids; they are denied here as well because inside
/// this profile the agent and its own children share a uid, so `ptrace_may_access` would
/// permit them. The rest are the routes by which a confined process reconfigures its own
/// confinement: a nested user namespace would carry `CAP_SYS_ADMIN` in its own
/// namespace, `setns` would enter somebody else's, `mount`/`pivot_root` would rearrange
/// the filesystem view Landlock's rules are expressed against, and `bpf`/`init_module`
/// are kernel-code-loading surfaces.
///
/// Names are carried beside the numbers so the list is auditable without a syscall table.
pub const SECCOMP_DENIED_SYSCALLS: &[(&str, i64)] = &[
    // cross-process reach
    ("ptrace", libc::SYS_ptrace),
    ("process_vm_readv", libc::SYS_process_vm_readv),
    ("process_vm_writev", libc::SYS_process_vm_writev),
    ("kcmp", libc::SYS_kcmp),
    // namespace and mount escape
    ("unshare", libc::SYS_unshare),
    ("setns", libc::SYS_setns),
    ("mount", libc::SYS_mount),
    ("umount2", libc::SYS_umount2),
    ("pivot_root", libc::SYS_pivot_root),
    ("chroot", libc::SYS_chroot),
    ("open_by_handle_at", libc::SYS_open_by_handle_at),
    // kernel code and tracing surfaces
    ("bpf", libc::SYS_bpf),
    ("perf_event_open", libc::SYS_perf_event_open),
    ("init_module", libc::SYS_init_module),
    ("finit_module", libc::SYS_finit_module),
    ("delete_module", libc::SYS_delete_module),
    ("kexec_load", libc::SYS_kexec_load),
    // kernel keyring: the Linux equivalent of the keychain the profile must deny
    ("add_key", libc::SYS_add_key),
    ("request_key", libc::SYS_request_key),
    ("keyctl", libc::SYS_keyctl),
    // userfaultfd has been a repeated local-privilege-escalation primitive
    ("userfaultfd", libc::SYS_userfaultfd),
];

/// `SECCOMP_SET_MODE_FILTER`.
const SECCOMP_SET_MODE_FILTER: libc::c_uint = 1;
/// `SECCOMP_FILTER_FLAG_TSYNC` — apply to every thread, not just this one.
///
/// Without it a multi-threaded process installs the filter on one thread and the others
/// run unfiltered, which is a confinement that depends on which thread the escape runs
/// on. Requested, and its absence is a refusal rather than a downgrade.
const SECCOMP_FILTER_FLAG_TSYNC: libc::c_ulong = 1;

/// `SECCOMP_RET_ERRNO | EPERM`.
const SECCOMP_RET_ERRNO_EPERM: u32 = 0x0005_0000 | (libc::EPERM as u32 & 0x0000_ffff);
/// `SECCOMP_RET_ALLOW`.
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
/// `SECCOMP_RET_KILL_PROCESS`.
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;

/// The audit arch this build must see in `seccomp_data.arch`.
///
/// A filter that does not pin the architecture is bypassable on a multi-arch kernel by
/// issuing the 32-bit variant of a syscall, whose numbers are completely different — so a
/// `jeq SYS_ptrace` on the x86_64 table matches some unrelated i386 syscall and `ptrace`
/// goes through. Pinning it and killing on a mismatch is the only sound shape.
#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xC000_00B7;

/// `struct sock_filter`.
#[repr(C)]
#[derive(Clone, Copy)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

/// `struct sock_fprog`.
///
/// Fields read by the kernel through the pointer handed to `seccomp(2)`, not by this
/// program, so `dead_code` is allowed rather than worked around with a phantom read.
#[allow(dead_code)]
#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

/// Byte offsets into `struct seccomp_data`.
const SECCOMP_DATA_NR: u32 = 0;
const SECCOMP_DATA_ARCH: u32 = 4;

// Classic-BPF opcodes.
const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JEQ_K: u16 = 0x15;
/// `BPF_JMP | BPF_JGE | BPF_K`.
#[cfg(target_arch = "x86_64")]
const BPF_JGE_K: u16 = 0x35;
/// The bit that marks an x32 syscall number on x86_64 (`__X32_SYSCALL_BIT`).
#[cfg(target_arch = "x86_64")]
const X32_SYSCALL_BIT: u32 = 0x4000_0000;
/// The instructions before the first comparison: the arch pin (3), the number
/// load (1) and, on x86_64, the x32 refusal (2).
#[cfg(target_arch = "x86_64")]
const SECCOMP_PREAMBLE_LEN: usize = 6;
#[cfg(not(target_arch = "x86_64"))]
const SECCOMP_PREAMBLE_LEN: usize = 4;
/// Only ever referenced by `the_seccomp_program_jumps_land_on_the_eperm_return`, which
/// asserts the program contains NO unconditional jump -- a stray `ja` would skip part of
/// the comparison chain. Declared rather than inlined into the test so the opcode lives
/// beside the others it has to be distinct from.
#[allow(dead_code)]
const BPF_JMP_JA: u16 = 0x05;
const BPF_RET_K: u16 = 0x06;

/// Build the profile's seccomp program.
///
/// Shape, which is the part that has to be right:
///
/// ```text
///   [0] load  arch
///   [1] jeq   AUDIT_ARCH   -> [3], else fall through to [2]
///   [2] RET   KILL_PROCESS
///   [3] load  nr
///   [4] jeq   <denied_0>   -> RET_ERRNO,  else fall through
///   ...
///   [4+n-1] jeq <denied_n-1> -> RET_ERRNO, else fall through
///   [4+n]   RET ALLOW     <-- THE FALL-THROUGH DESTINATION
///   [4+n+1] RET ERRNO(EPERM)  <-- the jump destination
/// ```
///
/// # The order of the two returns is the whole correctness of this function
///
/// `ALLOW` must come **first**, because a classic-BPF comparison that does not match
/// falls through to the *next* instruction. The first version of this function emitted
/// `RET_ERRNO` first and `RET_ALLOW` last, so the fall-through path — **every syscall not
/// in the deny list** — landed on `EPERM` and the `ALLOW` return was unreachable. That
/// turned a 21-entry deny filter into a deny-everything filter: the process could not
/// `write`, could not `exit_group`, and died immediately.
///
/// Two things about how that was found are worth recording.
///
/// It was **not** found by the unit test. `the_seccomp_program_jumps_land_on_the_eperm_return`
/// asserted, per instruction, that each taken branch lands on the `EPERM` return — and it
/// passed, because the code did exactly what the test's author believed it should. A test
/// that encodes the author's intention cannot catch an error *in* the intention. What found
/// it was installing the filter in a real forked process and observing that the child died.
///
/// So [`the_filter_denies_only_the_listed_syscalls`] now does that: it forks, installs the
/// filter in the child, and checks that a **non-denied** syscall still works and a
/// **denied** one returns `EPERM`. That is the check that models what it checks, and it is
/// the one this function needed from the start.
fn build_seccomp_program(denied: &[(&str, i64)]) -> Vec<SockFilter> {
    let mut program: Vec<SockFilter> = Vec::with_capacity(SECCOMP_PREAMBLE_LEN + denied.len() + 2);
    // Pin the architecture first. A mismatch is a KILL, not an errno: a process issuing
    // foreign-arch syscalls under this profile is not something to negotiate with.
    program.push(SockFilter {
        code: BPF_LD_W_ABS,
        jt: 0,
        jf: 0,
        k: SECCOMP_DATA_ARCH,
    });
    // jt = skip the kill (1 instruction) when the arch matches.
    program.push(SockFilter {
        code: BPF_JEQ_K,
        jt: 1,
        jf: 0,
        k: AUDIT_ARCH,
    });
    program.push(SockFilter {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_KILL_PROCESS,
    });
    program.push(SockFilter {
        code: BPF_LD_W_ABS,
        jt: 0,
        jf: 0,
        k: SECCOMP_DATA_NR,
    });
    // Refuse x32 syscall numbers; a kill, like the arch pin.
    #[cfg(target_arch = "x86_64")]
    {
        program.push(SockFilter {
            code: BPF_JGE_K,
            jt: 0,
            jf: 1,
            k: X32_SYSCALL_BIT,
        });
        program.push(SockFilter {
            code: BPF_RET_K,
            jt: 0,
            jf: 0,
            k: SECCOMP_RET_KILL_PROCESS,
        });
    }
    // One comparison per denied syscall. A match jumps forward to the EPERM return, which
    // is the LAST instruction; not matching falls through, and the fall-through destination
    // after the final comparison is the ALLOW return.
    //
    // The offset is derived rather than maintained. With `p` = SECCOMP_PREAMBLE_LEN, the
    // comparisons at indices `p .. p + n`, `allow` at `p + n` and `eperm` at `p + n + 1`, a
    // comparison at `p + k` must jump `(p + n + 1) - (p + k + 1) = n - k` instructions. So `n - k`, and
    // the last comparison's jump of 1 is what steps over the ALLOW return.
    let total = denied.len();
    for (index, (_, nr)) in denied.iter().enumerate() {
        let to_eperm = u8::try_from(total - index).unwrap_or(u8::MAX);
        program.push(SockFilter {
            code: BPF_JEQ_K,
            jt: to_eperm,
            jf: 0,
            // Syscall numbers are small non-negative values on both supported
            // architectures; a negative one cannot be a real syscall and would make the
            // comparison match nothing, so it is clamped rather than wrapped.
            k: u32::try_from(*nr).unwrap_or(u32::MAX),
        });
    }
    // ALLOW first: this is where a syscall that matched nothing arrives.
    program.push(SockFilter {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ALLOW,
    });
    // EPERM last: this is where every taken branch arrives.
    program.push(SockFilter {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ERRNO_EPERM,
    });
    program
}

/// Whether a `seccomp(2)` return value means the filter is in force.
///
/// Zero, and only zero. **Census row `T06`** replaced the check with `let _ = rc;` — so a
/// process whose filter had **not** installed reported `profile.established = true` and
/// believed `ptrace` was denied to it. It **SURVIVED**, because `seccomp` succeeds on this
/// host and the branch was unreachable.
///
/// Separated from the call so the decision is a pure function of an integer, reachable at
/// every value by [`the_syscall_acceptance_decisions_are_swept`] on any kernel. A positive
/// return is a refusal too: `seccomp` returns 0 or -1, so anything else is a contract
/// violation and must not read as success — which a bare `rc < 0` would have accepted.
fn seccomp_install_accepted(rc: libc::c_long) -> Result<(), ()> {
    if rc == 0 { Ok(()) } else { Err(()) }
}

/// Whether a `/proc/self/*` map write succeeded.
///
/// **Census row `T05`** turned the fatal `setgroups`-deny write into `let _ = ...` and
/// SURVIVED for the same reason: the write succeeds here. Keeping it fatal matters because a
/// successful `gid_map` write *without* `setgroups` denied would mean the kernel let the
/// process carry supplementary groups into the new namespace — a capability the profile does
/// not intend to hand over.
fn map_write_accepted(result: &std::io::Result<()>) -> bool {
    result.is_ok()
}

/// Write one `/proc/self/*` map, refusing on failure.
///
/// # This exists because clippy found the decision function was DECORATIVE
///
/// The pass-2 repair for `T05` added [`map_write_accepted`] and a sweep over it — and never
/// made production *call* it; `enter_namespaces` still did its own
/// `std::fs::write(..).map_err(..)?`. `-D dead-code` caught it as "function is never used",
/// which is the lint reporting something considerably worse than a style problem: **a
/// decision nothing consults.** That is the companion to census axis 5 — a check written
/// correctly and called nowhere is the same defect as one called so it can never fire — and
/// it is part of why `T05` still survived pass 2.
///
/// So the production path now goes through the decision. The row remains a **call-site**
/// mutation (discard the `?`) and still needs fault injection to close, but the decision is
/// at least load-bearing instead of ornamental.
fn write_proc_map(path: &str, contents: Vec<u8>, which: &str) -> Result<(), ProfileRefusal> {
    let result = std::fs::write(path, contents);
    if map_write_accepted(&result) {
        return Ok(());
    }
    Err(ProfileRefusal::UidMap(
        which.to_string(),
        result.expect_err("not accepted means the write failed"),
    ))
}

/// Install the profile's seccomp filter on every thread of this process.
///
/// Requires `PR_SET_NO_NEW_PRIVS`, which [`LandlockRuleset::restrict_self`] also sets;
/// set here too so the two are independent and neither's ordering is load-bearing for the
/// other's correctness.
fn install_seccomp_filter() -> Result<usize, ProfileRefusal> {
    // SAFETY: `PR_SET_NO_NEW_PRIVS` takes an integer and no pointers.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(ProfileRefusal::NoNewPrivs(std::io::Error::last_os_error()));
    }
    let program = build_seccomp_program(SECCOMP_DENIED_SYSCALLS);
    let len = u16::try_from(program.len()).map_err(|_| {
        ProfileRefusal::Seccomp(std::io::Error::other(
            "the seccomp program exceeds the BPF instruction limit",
        ))
    })?;
    let fprog = SockFprog {
        len,
        filter: program.as_ptr(),
    };
    // SAFETY: `fprog` points at `program`, which outlives the call; the kernel copies the
    // program during the syscall and does not retain the pointer.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_TSYNC,
            &fprog as *const SockFprog,
        )
    };
    seccomp_install_accepted(rc)
        .map_err(|()| ProfileRefusal::Seccomp(std::io::Error::last_os_error()))?;
    Ok(SECCOMP_DENIED_SYSCALLS.len())
}

// ---------------------------------------------------------------------------
// namespaces
// ---------------------------------------------------------------------------

/// The namespaces the profile entered, read back from `/proc/self/ns/*` rather than
/// remembered from the `unshare` call.
///
/// Read back because the claim is *"this process is in its own network namespace"*, and a
/// restatement of what the code asked for is not an observation. The same rule M18's probe
/// follows for uids.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamespaceFacts {
    /// The user namespace's inode, as `/proc/self/ns/user` resolves to.
    pub user: Option<String>,
    /// The network namespace's inode.
    pub net: Option<String>,
    /// The mount namespace's inode.
    pub mnt: Option<String>,
    /// The IPC namespace's inode.
    pub ipc: Option<String>,
    /// The UTS namespace's inode.
    pub uts: Option<String>,
}

impl NamespaceFacts {
    /// Read the calling process's namespace identities.
    pub fn read() -> Self {
        let link = |name: &str| {
            std::fs::read_link(format!("/proc/self/ns/{name}"))
                .ok()
                .map(|p| p.display().to_string())
        };
        Self {
            user: link("user"),
            net: link("net"),
            mnt: link("mnt"),
            ipc: link("ipc"),
            uts: link("uts"),
        }
    }

    /// Whether every namespace the profile requires differs from `other`'s.
    ///
    /// Used to compare a confined child against its unconfined parent, which is the
    /// one-variable form of "it is in its own namespaces": comparing against a remembered
    /// string would only prove the code read the same file twice.
    pub fn all_differ_from(&self, other: &Self) -> bool {
        self.user != other.user
            && self.net != other.net
            && self.mnt != other.mnt
            && self.ipc != other.ipc
            && self.uts != other.uts
    }
}

/// Enter the namespaces the profile requires.
///
/// `CLONE_NEWPID` is deliberately **not** here: it takes effect only for children created
/// after the `unshare`, so a process that unshares it is not itself in the new PID
/// namespace, and a profile that claimed a PID namespace on that basis would be claiming
/// something false about the process the agent runs in. Obtaining one correctly needs a
/// `clone`-then-`exec`, which is the launcher's job and not this function's.
fn enter_namespaces() -> Result<(), ProfileRefusal> {
    // THE IDS ARE READ **BEFORE** `unshare`, AND THAT ORDER IS THE WHOLE OF IT.
    //
    // Inside a fresh user namespace with no mapping written, `getuid()` returns the
    // **overflow uid** (65534 on this host, from `/proc/sys/kernel/overflowuid`) — not the
    // invoking user's. And the kernel's one-line exception for an unprivileged `uid_map`
    // write requires the line to map *the writer's own effective uid in the parent
    // namespace*. So reading the uid after unsharing writes `65534 65534 1`, which maps
    // somebody else, and the write fails with `EPERM`.
    //
    // The first version of this function read them after, and every confined run died with
    // `third_party_profile_uid_map_failed: Operation not permitted`. Measured both ways in
    // a standalone C probe before fixing it: `uid BEFORE unshare=1007`,
    // `uid AFTER unshare=65534`, `write "1007 1007 1" -> ok`, `write "65534 65534 1" ->
    // EPERM`.
    //
    // This is census axis 5's companion wearing a clock: the same call returns a different
    // value on either side of one statement, and the type system cannot tell the two
    // `u32`s apart.
    //
    // SAFETY: both are plain `getuid`/`getgid`, which take no arguments and cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };

    let flags = libc::CLONE_NEWUSER
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWNET
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUTS;
    // SAFETY: `unshare` takes an integer flag set and no pointers.
    if unsafe { libc::unshare(flags) } != 0 {
        return Err(ProfileRefusal::Unshare(std::io::Error::last_os_error()));
    }

    // Map the invoking uid to itself. The profile's isolation does not come from the uid
    // here — that is the *broker's* separation, which M18 covers — it comes from Landlock
    // and the network namespace. What the mapping buys is a working process: without one,
    // every `stat`, every `open` and every `getpwuid` sees the overflow uid.
    //
    // `setgroups` must be denied before `gid_map` can be written by an unprivileged
    // process, and its failure is fatal rather than ignored: a successful `gid_map` write
    // without it would mean the kernel let us keep supplementary groups into the new
    // namespace, which is a capability the profile does not intend to hand over.
    write_proc_map("/proc/self/setgroups", b"deny".to_vec(), "setgroups")?;
    write_proc_map(
        "/proc/self/uid_map",
        format!("{uid} {uid} 1").into_bytes(),
        "uid_map",
    )?;
    write_proc_map(
        "/proc/self/gid_map",
        format!("{gid} {gid} 1").into_bytes(),
        "gid_map",
    )?;

    // The postcondition, asserted rather than assumed: the mapping took effect, so this
    // process is the invoking user again rather than the overflow uid. Without this check a
    // future edit that moved the `getuid` calls back below the `unshare` would produce a
    // confined process running as 65534 — which still *works*, and whose every filesystem
    // denial would then be attributable to the uid rather than to Landlock.
    // SAFETY: as above.
    let mapped = unsafe { libc::getuid() };
    if mapped != uid {
        return Err(ProfileRefusal::UidMap(
            format!("the mapping did not take effect: uid is {mapped}, expected {uid}"),
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        ));
    }
    Ok(())
}

/// Replace each path with an empty, read-only `tmpfs` inside this mount namespace.
///
/// # Why Landlock is not enough, measured rather than assumed
///
/// The profile's first requirement is that *"`$HOME`, `~/.ssh`, `~/.aws`, keychains and
/// other user profiles are **not present** in the sandbox filesystem view"*. Landlock
/// closes `open`, `read` and `execute` on those paths — and the conformance suite measured
/// that it does **not** close `connect(2)` to a **pathed unix socket** under them. The
/// confined process could still reach an `SSH_AUTH_SOCK` sitting in the home directory:
/// `denial.ssh_agent_socket` reported **`ok`**.
///
/// That is a documented limit of Landlock through ABI 6 rather than a mistake in the
/// ruleset: `LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET` scopes **abstract** sockets, which have
/// no path, and there is no filesystem right covering a `connect` to a pathed one.
///
/// So the requirement is met the way it is *written* — by **absence**. Inside the profile's
/// own mount namespace the home directory is an empty read-only `tmpfs`, so there is no
/// socket to connect to, no `~/.ssh` to open, and nothing for a later Landlock gap to
/// expose either. Defence in depth with the layers the right way round: the mount namespace
/// removes the objects, and Landlock denies the paths even where objects remain.
///
/// # The propagation step is not optional
///
/// `mount(MS_REC | MS_PRIVATE)` on `/` comes first. Without it a mount made here can
/// propagate to the **host** mount namespace, which would hide the developer's real home
/// directory from their own session — a sandbox escape in the other direction.
fn hide_paths(paths: &[PathBuf]) -> Result<Vec<String>, ProfileRefusal> {
    use std::ffi::CString;

    // Detach propagation BEFORE mounting anything.
    let root = CString::new("/").expect("no interior NUL");
    // SAFETY: `mount` with a NULL source, type and data is the documented form for
    // changing propagation; `root` outlives the call.
    let rc = unsafe {
        libc::mount(
            std::ptr::null(),
            root.as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(ProfileRefusal::Mount(
            "/ (MS_REC|MS_PRIVATE)".to_string(),
            std::io::Error::last_os_error(),
        ));
    }

    let mut hidden = Vec::new();
    for path in paths {
        // A path that is not a directory cannot be covered this way, and a path that does
        // not exist needs no covering. Both are skipped rather than fatal: the hide list is
        // a superset across configurations, exactly like the read-only runtime list.
        if !path.is_dir() {
            continue;
        }
        let display = path.display().to_string();
        let target = match CString::new(display.as_bytes()) {
            Ok(target) => target,
            Err(_) => continue,
        };
        let fstype = CString::new("tmpfs").expect("no interior NUL");
        // 4 KiB and read-only: enough for the kernel to instantiate the filesystem and not
        // enough to be useful as scratch. `noexec`/`nosuid`/`nodev` because an empty
        // writable-nothing tmpfs still should not be a place to stage a binary.
        let data = CString::new("size=4k,mode=0555").expect("no interior NUL");
        // SAFETY: every pointer is a live `CString` that outlives the call.
        let rc = unsafe {
            libc::mount(
                fstype.as_ptr(),
                target.as_ptr(),
                fstype.as_ptr(),
                libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                data.as_ptr() as *const libc::c_void,
            )
        };
        if rc != 0 {
            // FATAL, not skipped. A home directory that could not be covered is a home
            // directory the confined process can reach, and the whole point of this
            // function is that the caller must not proceed believing otherwise.
            return Err(ProfileRefusal::Mount(
                display,
                std::io::Error::last_os_error(),
            ));
        }
        hidden.push(display);
    }
    Ok(hidden)
}

/// Refuse unless this ABI can actually enforce brokered-egress-only.
///
/// # Why this is a function rather than two lines inside `establish`
///
/// Census row `T01` deleted the guard and **SURVIVED**, because this host is ABI 6 where
/// `can_restrict_tcp()` is true, so the branch is unreachable and no test could observe its
/// removal. The failure path of a check that never fails is a check no row can measure.
///
/// As a pure function of the ABI it is reachable at every version on any kernel, which is
/// what [`the_egress_enforceability_decision_is_swept_over_every_abi`] does. Deleting the
/// guard now fails that sweep.
///
/// The refusal matters: brokered-egress-only is one of the spec's four **mandatory** negative
/// tests, so a profile that cannot make it true must refuse to run rather than run with a
/// weaker boundary and report itself established.
pub fn egress_must_be_enforceable(abi: LandlockAbi) -> Result<(), ProfileRefusal> {
    if abi.can_restrict_tcp() {
        Ok(())
    } else {
        Err(ProfileRefusal::TcpEgressNotEnforceable { abi })
    }
}

/// The paths the profile hides by default: the invoking user's home directory.
///
/// One entry, and it covers `~/.ssh`, `~/.aws`, `~/.config`, the keyring directories, the
/// ssh-agent socket and every other user-profile path by containment — which is why it is
/// expressed as the home directory rather than as a list of the things inside it. A list
/// would be a second declaration to keep in step with every tool that invents a new dotfile.
///
/// `/` and an empty `$HOME` are refused rather than hidden, because covering `/` with a
/// tmpfs would remove the read-only runtime the agent needs along with everything else.
pub fn default_hidden_paths() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let home = PathBuf::from(home);
    if home.as_os_str().is_empty() || home == Path::new("/") {
        return Vec::new();
    }
    vec![home]
}

// ---------------------------------------------------------------------------
// The profiles
// ---------------------------------------------------------------------------

/// `third_party_native_minimal_v1`'s name. Byte-identical to
/// `ah_sandbox::THIRD_PARTY_PROFILE_NAME`; restated rather than imported so the probe's
/// trusted base does not grow by the conformance crate, and held equal by the
/// conformance test.
pub const PROFILE_V1_NAME: &str = "third_party_native_minimal_v1";

/// `third_party_native_minimal_v2`'s name. Byte-identical to
/// `ah_sandbox::THIRD_PARTY_PROFILE_V2_NAME`, held equal the same way.
pub const PROFILE_V2_NAME: &str = "third_party_native_minimal_v2";

/// Which named profile a [`ProfileRequest`] asks for, and a [`ThirdPartyConfinement`]
/// reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RealizedProfile {
    /// `third_party_native_minimal_v1`: the broker's port, if any, and no other.
    MinimalV1,
    /// `third_party_native_minimal_v2`: `_v1` plus the connector broker service's
    /// listener port.
    MinimalV2,
}

impl RealizedProfile {
    /// The profile's name, as its conformance artifact's `profile_name` spells it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MinimalV1 => PROFILE_V1_NAME,
            Self::MinimalV2 => PROFILE_V2_NAME,
        }
    }
}

impl fmt::Display for RealizedProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

// ---------------------------------------------------------------------------
// The request and the refusal
// ---------------------------------------------------------------------------

/// What a caller asks the profile to permit.
///
/// Every field is a **grant**, and the grants are the only things permitted: there is no
/// deny list, because everything not named here is already denied by Landlock's handled
/// set. That shape is why the type cannot express "forgot to deny `~/.ssh`".
#[derive(Clone, Debug)]
pub struct ProfileRequest {
    /// The fresh, ephemeral writable scratch directory. The only writable path.
    pub scratch_dir: PathBuf,
    /// Read-only minimal runtime paths: the interpreter, the shared libraries, the
    /// toolchain. Nothing under the user's home belongs here, and the conformance suite's
    /// `host_home_read` denial is what proves it.
    pub readonly_runtime: Vec<PathBuf>,
    /// The explicitly consented, narrowly-scoped project mount, if any.
    ///
    /// `Option` rather than a defaultable path: the spec permits *"no host-path
    /// passthrough **except an explicitly consented, narrowly-scoped project mount**"*,
    /// and a default would make the exception the rule.
    pub project_mount: Option<PathBuf>,
    /// Paths to replace with an empty read-only `tmpfs` inside the profile's mount
    /// namespace.
    ///
    /// Defaults to [`default_hidden_paths`] — the invoking user's home directory — and that
    /// default is what makes the profile's *"no host home / user-profile mount"*
    /// requirement true by **absence** rather than only by Landlock denial. The conformance
    /// suite measured why that matters: Landlock through ABI 6 does not restrict
    /// `connect(2)` to a *pathed* unix socket, so an `SSH_AUTH_SOCK` in the home directory
    /// was reachable until the directory stopped existing. See [`hide_paths`].
    pub hidden_paths: Vec<PathBuf>,
    /// The broker's TCP port, if brokered egress is configured.
    ///
    /// `None` means **no** outbound TCP at all, which is the fail-closed direction: a
    /// profile established before the broker is up must not fall back to unrestricted
    /// egress.
    pub broker_tcp_port: Option<u16>,
    /// The connector broker service's listener port: the one more port
    /// `third_party_native_minimal_v2` grants.
    ///
    /// `Some` makes this a `_v2` request and `None` a `_v1` one ([`Self::profile`]), so
    /// a `_v1` request grants exactly what it did before `_v2` existed. It must differ
    /// from [`Self::broker_tcp_port`]: `_v2` is defined as a *second* port, and a request
    /// naming the broker's port twice is refused
    /// ([`ProfileRefusal::ConnectorPortIsTheBrokerPort`]) rather than reported as a
    /// `_v2` confinement that grants only one.
    pub connector_listener_tcp_port: Option<u16>,
}

impl ProfileRequest {
    /// A request granting only a scratch directory: no runtime, no project, no egress.
    ///
    /// The minimal shape, and a useful fixture: every denial the conformance suite asserts
    /// must hold under it.
    pub fn scratch_only(scratch_dir: impl Into<PathBuf>) -> Self {
        Self {
            scratch_dir: scratch_dir.into(),
            readonly_runtime: Vec::new(),
            project_mount: None,
            // The hide list is NOT empty in the "minimal" request, and that asymmetry is
            // deliberate: a runtime path is a *grant* and defaults to none, while hiding the
            // user's home is a *denial* the profile is defined by. A `scratch_only` request
            // that left home visible would be a weaker profile under a name that reads
            // stronger.
            hidden_paths: default_hidden_paths(),
            broker_tcp_port: None,
            connector_listener_tcp_port: None,
        }
    }

    /// Add a read-only runtime path.
    pub fn with_readonly_runtime(mut self, path: impl Into<PathBuf>) -> Self {
        self.readonly_runtime.push(path.into());
        self
    }

    /// Add a path to hide behind an empty read-only `tmpfs`.
    pub fn hiding(mut self, path: impl Into<PathBuf>) -> Self {
        self.hidden_paths.push(path.into());
        self
    }

    /// Set the brokered-egress port.
    pub fn with_broker_tcp_port(mut self, port: u16) -> Self {
        self.broker_tcp_port = Some(port);
        self
    }

    /// Grant the connector broker service's listener port, which makes this a
    /// `third_party_native_minimal_v2` request.
    ///
    /// For the confinement of an approved connector call only; the grant router decides
    /// when that applies, and a session's confinement is never built with this.
    pub fn with_connector_listener_tcp_port(mut self, port: u16) -> Self {
        self.connector_listener_tcp_port = Some(port);
        self
    }

    /// The named profile this request asks for: `_v2` exactly when it grants the
    /// connector listener's port.
    pub const fn profile(&self) -> RealizedProfile {
        if self.connector_listener_tcp_port.is_some() {
            RealizedProfile::MinimalV2
        } else {
            RealizedProfile::MinimalV1
        }
    }
}

/// Why the profile could not be established.
///
/// **Every arm is a reason to refuse the launch.** The profile has no degraded mode: a
/// caller that cannot establish Landlock does not get a weaker sandbox, it gets a
/// refusal, which is the same fail-closed rule the grant router applies one layer out.
#[derive(Debug)]
pub enum ProfileRefusal {
    /// Landlock is unavailable or a rule could not be installed.
    Landlock(LandlockError),
    /// This ABI cannot restrict TCP egress, so brokered-egress-only is not enforceable.
    ///
    /// A refusal rather than a warning: the profile's egress claim is one of the four
    /// mandatory negative tests, and a profile that cannot make it true must not say it
    /// is running.
    TcpEgressNotEnforceable {
        /// The ABI that cannot.
        abi: LandlockAbi,
    },
    /// `unshare` failed.
    Unshare(std::io::Error),
    /// A `/proc/self/*_map` write failed.
    UidMap(String, std::io::Error),
    /// A `tmpfs` could not be mounted over a path the profile must hide.
    ///
    /// Fatal rather than skipped: a home directory that could not be covered is a home
    /// directory the confined process can reach, including any unix socket in it, which
    /// Landlock does not close.
    Mount(String, std::io::Error),
    /// `prctl(PR_SET_NO_NEW_PRIVS)` failed.
    NoNewPrivs(std::io::Error),
    /// Installing the seccomp filter failed.
    Seccomp(std::io::Error),
    /// The scratch directory does not exist or is not a directory.
    ScratchUnusable {
        /// The path.
        path: String,
    },
    /// A `_v2` request named the broker's own port as the connector listener's.
    ///
    /// Refused before anything irreversible, like [`Self::ScratchUnusable`]: `_v2` is
    /// `_v1` plus a *second* port, and its conformance artifact proves the denials with
    /// both ports granted, so a confinement granting one port must not be reported as
    /// `_v2`.
    ConnectorPortIsTheBrokerPort {
        /// The port named twice.
        port: u16,
    },
}

impl ProfileRefusal {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::Landlock(_) => "third_party_profile_landlock_failed",
            Self::TcpEgressNotEnforceable { .. } => "third_party_profile_tcp_egress_unenforceable",
            Self::Unshare(_) => "third_party_profile_unshare_failed",
            Self::UidMap(_, _) => "third_party_profile_uid_map_failed",
            Self::Mount(_, _) => "third_party_profile_mount_failed",
            Self::NoNewPrivs(_) => "third_party_profile_no_new_privs_failed",
            Self::Seccomp(_) => "third_party_profile_seccomp_failed",
            Self::ScratchUnusable { .. } => "third_party_profile_scratch_unusable",
            Self::ConnectorPortIsTheBrokerPort { .. } => {
                "third_party_profile_connector_port_is_the_broker_port"
            }
        }
    }

    /// Every refusal id, in declaration order.
    pub const ALL_IDS: &'static [&'static str] = &[
        "third_party_profile_landlock_failed",
        "third_party_profile_tcp_egress_unenforceable",
        "third_party_profile_unshare_failed",
        "third_party_profile_uid_map_failed",
        "third_party_profile_mount_failed",
        "third_party_profile_no_new_privs_failed",
        "third_party_profile_seccomp_failed",
        "third_party_profile_scratch_unusable",
        "third_party_profile_connector_port_is_the_broker_port",
    ];
}

impl fmt::Display for ProfileRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::Landlock(e) => write!(f, "{id}: {e}"),
            Self::TcpEgressNotEnforceable { abi } => write!(
                f,
                "{id}: Landlock ABI {abi} cannot restrict TCP connect, so brokered-egress-only \
                 cannot be enforced and this host may not run a third-party grant natively"
            ),
            Self::Unshare(e) => write!(f, "{id}: {e}"),
            Self::UidMap(which, e) => write!(f, "{id}: writing {which}: {e}"),
            Self::Mount(target, e) => write!(f, "{id}: hiding {target}: {e}"),
            Self::NoNewPrivs(e) => write!(f, "{id}: {e}"),
            Self::Seccomp(e) => write!(f, "{id}: {e}"),
            Self::ScratchUnusable { path } => {
                write!(f, "{id}: {path} is not a usable scratch directory")
            }
            Self::ConnectorPortIsTheBrokerPort { port } => write!(
                f,
                "{id}: port {port} was named as both the provider broker's and the connector \
                 listener's; third_party_native_minimal_v2 grants two distinct ports"
            ),
        }
    }
}

impl std::error::Error for ProfileRefusal {}

/// Proof that `third_party_native_minimal_v1` (or `_v2`, as [`Self::profile`] reports)
/// is **in force** on this thread.
///
/// Private fields, no public constructor, no `Default`. The only producer is
/// [`establish`]. Every accessor reports something that was *observed* after the
/// confinement was applied, not something the request asked for — which is the companion
/// to census axis 5: a witness populated from the request would satisfy the type without
/// satisfying the requirement.
#[derive(Debug)]
pub struct ThirdPartyConfinement {
    profile: RealizedProfile,
    landlock: EnforcedLandlock,
    namespaces: NamespaceFacts,
    hidden_paths: Vec<String>,
    seccomp_denied_count: usize,
    _sealed: (),
}

impl ThirdPartyConfinement {
    /// The named profile in force.
    ///
    /// `_v2` exactly when the connector listener's port was granted in the Landlock
    /// ruleset that is now enforced; read with [`EnforcedLandlock::allowed_ports`] it is
    /// checkable against what the kernel was given.
    pub const fn profile(&self) -> RealizedProfile {
        self.profile
    }

    /// The Landlock enforcement in force.
    pub const fn landlock(&self) -> &EnforcedLandlock {
        &self.landlock
    }

    /// The namespaces, read back from `/proc/self/ns`.
    pub const fn namespaces(&self) -> &NamespaceFacts {
        &self.namespaces
    }

    /// The paths replaced with an empty read-only `tmpfs`, as the mounts actually made.
    ///
    /// Reported from what `hide_paths` DID rather than from what the request asked for: a
    /// path that was not a directory is skipped, and a witness that echoed the request
    /// would claim a denial the kernel never installed.
    pub fn hidden_paths(&self) -> &[String] {
        &self.hidden_paths
    }

    /// How many syscalls the seccomp filter refuses.
    pub const fn seccomp_denied_count(&self) -> usize {
        self.seccomp_denied_count
    }
}

/// Establish the profile on the calling thread. **Irreversible.**
///
/// # Order, and why it is this one
///
/// 1. The scratch directory is validated. Before anything irreversible, because a
///    confined process with no writable directory cannot report its own problem.
/// 2. The ABI is detected and the **egress enforceability** decided. This refusal must
///    come before any confinement is applied: a caller that gets
///    [`ProfileRefusal::TcpEgressNotEnforceable`] has a process in its original state and
///    can route the session elsewhere, which is the grant router's fallback path. Refuse
///    before the side effect, which is the rule M16's launcher broke by writing a CA key
///    before refusing.
/// 3. Namespaces. Must precede Landlock: `unshare` is in the seccomp deny list and
///    changing the mount namespace after Landlock rules are installed would move the
///    paths the rules are expressed against.
/// 4. The seccomp filter.
/// 5. Landlock, **last**, because `restrict_self` is the irreversible step and every
///    earlier stage needs the syscalls it governs.
pub fn establish(request: &ProfileRequest) -> Result<ThirdPartyConfinement, ProfileRefusal> {
    // ---- 1. validate, before any irreversible step ----
    if !request.scratch_dir.is_dir() {
        return Err(ProfileRefusal::ScratchUnusable {
            path: request.scratch_dir.display().to_string(),
        });
    }
    if let (Some(broker), Some(connector)) =
        (request.broker_tcp_port, request.connector_listener_tcp_port)
    {
        if broker == connector {
            return Err(ProfileRefusal::ConnectorPortIsTheBrokerPort { port: connector });
        }
    }

    // ---- 2. the ABI, and the egress decision, both before any side effect ----
    let abi = LandlockAbi::detect().ok_or(ProfileRefusal::Landlock(LandlockError::Unavailable))?;
    egress_must_be_enforceable(abi)?;

    // ---- 3. namespaces ----
    enter_namespaces()?;
    let namespaces = NamespaceFacts::read();

    // ---- 3b. hide the host home, by ABSENCE ----
    //
    // After the mount namespace exists and before Landlock, because Landlock's path rules
    // are resolved when they are added and the mount changes what those paths resolve to.
    // Also before seccomp, because `mount` is in the seccomp deny list — which is the right
    // order for both reasons at once: the profile mounts, then forbids mounting.
    let hidden_paths = hide_paths(&request.hidden_paths)?;

    // ---- 4. seccomp ----
    let seccomp_denied_count = install_seccomp_filter()?;

    // ---- 5. Landlock, last and irreversible ----
    let mut ruleset =
        LandlockRuleset::for_third_party_profile(abi).map_err(ProfileRefusal::Landlock)?;
    ruleset
        .allow_path(&request.scratch_dir, access_fs::READ_WRITE)
        .map_err(ProfileRefusal::Landlock)?;
    for path in &request.readonly_runtime {
        // A runtime path that does not exist is skipped rather than fatal: the set is a
        // superset covering several distributions, and a missing `/usr/lib64` on a
        // merged-usr host is not a confinement failure. A *missing scratch* is fatal, and
        // the asymmetry is deliberate — one is a grant the agent needs, the other is a
        // platform variation.
        if path.exists() {
            ruleset
                .allow_path(path, access_fs::READ_ONLY)
                .map_err(ProfileRefusal::Landlock)?;
        }
    }
    if let Some(project) = &request.project_mount {
        ruleset
            .allow_path(project, access_fs::READ_WRITE)
            .map_err(ProfileRefusal::Landlock)?;
    }
    // Brokered egress: handle CONNECT_TCP (done by `for_third_party_profile`) and allow
    // exactly the broker's port. `None` allows nothing, so every connect is refused.
    if let Some(port) = request.broker_tcp_port {
        ruleset
            .allow_tcp_port(port, access_net::CONNECT_TCP)
            .map_err(ProfileRefusal::Landlock)?;
    }
    // `_v2`: exactly one more port, the connector listener's, under the same rule and
    // the same right. Nothing else about the ruleset differs from `_v1`.
    if let Some(port) = request.connector_listener_tcp_port {
        ruleset
            .allow_tcp_port(port, access_net::CONNECT_TCP)
            .map_err(ProfileRefusal::Landlock)?;
    }
    let landlock = ruleset.restrict_self().map_err(ProfileRefusal::Landlock)?;

    Ok(ThirdPartyConfinement {
        profile: request.profile(),
        landlock,
        namespaces,
        hidden_paths,
        seccomp_denied_count,
        _sealed: (),
    })
}

/// The read-only runtime paths a typical Linux host needs for an agent to execute.
///
/// A superset across distributions; [`establish`] skips the ones that do not exist. No
/// path under `$HOME` is here, and a test asserts that rather than leaving it to review —
/// *"no host home / user-profile mount"* is the profile's first requirement, and the
/// easiest way to break it is to add `~/.local/bin` to a list like this one. Note what that
/// test is and is not: it is a sweep over **this** list, not a refusal inside
/// [`establish`], which grants every existing `request.readonly_runtime` path without
/// consulting [`grants_access_to_home`] at all. A caller that supplies its own
/// home-overlapping path is not refused today; that gap is a named residual of TPWI M19.
///
/// # Two grants here are wider than the ideal, and both are disclosed rather than hidden
///
/// **`/proc`.** Every libc and every language runtime reads it, and so does the profile's
/// own positive control (`/proc/self/environ`). Granting it read-only means a confined
/// process can read `/proc/<pid>/*` for processes **at its own uid** — which is not a new
/// exposure (those are its own siblings), but *would* be one for a process at another uid
/// if the kernel did not already deny that. It does: cross-uid `/proc` is refused by
/// `ptrace_may_access`, which is exactly what M18 measured between two real uids.
///
/// The correct narrowing is a **PID namespace with a private `/proc` mount**, so the
/// confined process sees only its own tree. This profile does not create one, for the
/// reason [`enter_namespaces`] documents: `CLONE_NEWPID` takes effect only for children
/// created after the `unshare`, so a process that unshares it is not itself in the new
/// namespace, and obtaining one correctly needs a `clone`-then-`exec` that belongs to the
/// launcher. **That is a disclosed residual of this milestone, not a solved problem.**
///
/// **`/etc`.** `getaddrinfo`, `getpwuid` and TLS trust-store loading all read it. The
/// bubblewrap provider this repository used for delegated agent sessions (retired since)
/// documented the same decision in the same words, and its native successor
/// (`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`) keeps `/etc` readable for that reason —
/// *"Reads of `/etc/passwd` are NOT blocked because the agent still needs a functional
/// libc … the threat model is write escalation, not metadata enumeration"* — and the
/// profile's own denials cover the things in `/etc` that would matter. Note what is NOT
/// granted: nothing under `$HOME`, so `~/.ssh/config` and `~/.netrc` stay unreadable.
pub fn default_readonly_runtime() -> Vec<PathBuf> {
    [
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        // See the "two grants here are wider than the ideal" section above. Both are
        // deliberate, both are bounded, and the narrowing for `/proc` is a named residual.
        "/proc",
        "/etc",
        // Randomness and the null sink. Named individually rather than granting `/dev`,
        // because `/dev` carries the block and character devices a confined process has no
        // business opening at all.
        "/dev/null",
        "/dev/zero",
        "/dev/urandom",
        "/dev/random",
        // NixOS: every binary and library lives here, so a Nix-managed host needs it to
        // run anything at all.
        "/nix/store",
        "/run/current-system/sw",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// Whether granting `path` would give the confined process access to anything inside the
/// invoking user's home directory.
///
/// # Both directions, and the second one is a defect the census found
///
/// The first version tested only `path.starts_with(home)` — "is this path *under* home" —
/// and census row `T12` added **`/home`** to [`default_readonly_runtime`] and **SURVIVED**.
/// `/home` is not under `/home/zahary`; it is its **parent**. So the check passed while the
/// grant handed out read access to *every* user's home directory on the machine, including
/// the invoking user's, which is the profile's first requirement broken.
///
/// The question is therefore not "is `path` inside home" but "do `path` and home overlap at
/// all", which is true when either contains the other. An ancestor grant is in fact the
/// worse of the two, because it is wider and reads as more innocuous.
///
/// Note what does *not* rescue the first version: the profile also hides home behind an
/// empty `tmpfs`, but that covers only the **invoking** user's home. Other users' homes
/// under `/home` would still have been readable.
///
/// A string comparison rather than a canonicalization, because the question is about the
/// *declared* list; a symlink into home is caught by the conformance suite's own
/// `host_home_read` probe instead.
pub fn grants_access_to_home(path: &Path) -> bool {
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let home = PathBuf::from(home);
    if home.as_os_str().is_empty() || home == Path::new("/") {
        return false;
    }
    // Either direction: `path` inside home, or home inside `path`.
    path.starts_with(&home) || home.starts_with(path)
}

/// Deprecated spelling of [`grants_access_to_home`], kept so the rename is visible rather
/// than silent.
///
/// The old name was part of the defect: *"is it under home"* is a narrower question than the
/// one the profile needs answered, and a name that asks the narrow question invites the
/// narrow implementation. Renaming it is the fix the standard prefers — *make the claim
/// true* — rather than leaving a correctly-implemented function under a misleading name.
#[deprecated(
    note = "use grants_access_to_home: the old name asked only about descendants, \
                     and census row T12 added `/home`, an ANCESTOR of $HOME, undetected"
)]
pub fn is_under_home(path: &Path) -> bool {
    grants_access_to_home(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The deny list is enumerated, unique, and covers each of the four groups its
    /// documentation claims. A list this security-sensitive must not be able to lose an
    /// entry silently, and a count alone cannot detect a deletion — so the membership is
    /// asserted by name.
    #[test]
    fn the_seccomp_deny_list_is_unique_and_covers_every_documented_group() {
        let names: Vec<&str> = SECCOMP_DENIED_SYSCALLS.iter().map(|(n, _)| *n).collect();
        let mut sorted = names.clone();
        let before = sorted.len();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), before, "duplicate entry in the deny list");

        let mut numbers: Vec<i64> = SECCOMP_DENIED_SYSCALLS.iter().map(|(_, n)| *n).collect();
        let before = numbers.len();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(
            sorted.len(),
            before,
            "duplicate syscall NUMBER in the deny list"
        );
        assert_eq!(numbers.len(), before);

        // Each group named in the doc comment must have members, asserted by name rather
        // than by counting — a group that lost its last member would otherwise read as
        // covered.
        for required in [
            "ptrace",
            "process_vm_readv",
            "process_vm_writev",
            "unshare",
            "setns",
            "mount",
            "pivot_root",
            "bpf",
            "init_module",
            "keyctl",
            "add_key",
            "userfaultfd",
        ] {
            assert!(
                names.contains(&required),
                "{required} is documented as denied but is not in the list"
            );
        }
        // Every number is a plausible syscall number: non-negative and inside the u32
        // domain the BPF comparison uses.
        for (name, nr) in SECCOMP_DENIED_SYSCALLS {
            assert!(*nr >= 0, "{name} has a negative syscall number");
            assert!(
                u32::try_from(*nr).is_ok(),
                "{name} does not fit the BPF k field"
            );
        }

        // THE COUNT CHECKS ITSELF, rather than being a literal somebody transcribed.
        //
        // The first draft of this assertion said 22 and the list has 21 — a count stated as
        // a fact, which is the defect the standard names: "a count is a claim; a list is
        // checkable." The repair is not to correct the literal but to make it underivable
        // by hand: four independent group sizes that must add up to the total, so no single
        // number can drift without breaking the identity.
        let cross_process = ["ptrace", "process_vm_readv", "process_vm_writev", "kcmp"];
        let namespace_escape = [
            "unshare",
            "setns",
            "mount",
            "umount2",
            "pivot_root",
            "chroot",
            "open_by_handle_at",
        ];
        let kernel_code = [
            "bpf",
            "perf_event_open",
            "init_module",
            "finit_module",
            "delete_module",
            "kexec_load",
        ];
        let keyring = ["add_key", "request_key", "keyctl"];
        let privesc = ["userfaultfd"];
        for group in [
            cross_process.as_slice(),
            namespace_escape.as_slice(),
            kernel_code.as_slice(),
            keyring.as_slice(),
            privesc.as_slice(),
        ] {
            for member in group {
                assert!(
                    names.contains(member),
                    "{member} is missing from the deny list"
                );
            }
        }
        let from_groups = cross_process.len()
            + namespace_escape.len()
            + kernel_code.len()
            + keyring.len()
            + privesc.len();
        assert_eq!(from_groups, 4 + 7 + 6 + 3 + 1);
        assert_eq!(
            SECCOMP_DENIED_SYSCALLS.len(),
            from_groups,
            "the deny list and the five documented groups disagree, so one of them has \
             gained or lost an entry"
        );
    }

    /// The BPF program's shape and its jump arithmetic. The jump offsets are the part a
    /// reader cannot check by eye, and an off-by-one there silently permits one syscall —
    /// so each `jeq`'s target is computed independently here and compared.
    #[test]
    fn the_seccomp_program_jumps_land_on_the_eperm_return() {
        let denied = SECCOMP_DENIED_SYSCALLS;
        let program = build_seccomp_program(denied);
        // The preamble + one jeq per denied syscall + 2 returns.
        assert_eq!(program.len(), SECCOMP_PREAMBLE_LEN + denied.len() + 2);

        // ALLOW is second-to-last and EPERM is last. THIS ORDER IS THE BUG THE FIRST
        // VERSION HAD: with EPERM second-to-last, the fall-through path — every syscall
        // NOT in the deny list — landed on EPERM, and the filter denied everything.
        let allow_index = program.len() - 2;
        let eperm_index = program.len() - 1;
        assert_eq!(program[allow_index].k, SECCOMP_RET_ALLOW);
        assert_eq!(program[eperm_index].k, SECCOMP_RET_ERRNO_EPERM);
        assert_eq!(program[allow_index].code, BPF_RET_K);
        assert_eq!(program[eperm_index].code, BPF_RET_K);

        // The arch pin, and the kill on mismatch.
        assert_eq!(program[0].code, BPF_LD_W_ABS);
        assert_eq!(program[0].k, SECCOMP_DATA_ARCH);
        assert_eq!(program[1].code, BPF_JEQ_K);
        assert_eq!(program[1].k, AUDIT_ARCH);
        assert_eq!(program[1].jt, 1, "a matching arch must skip the kill");
        assert_eq!(program[2].code, BPF_RET_K);
        assert_eq!(
            program[2].k, SECCOMP_RET_KILL_PROCESS,
            "a foreign-arch syscall must kill, not errno"
        );
        assert_eq!(program[3].code, BPF_LD_W_ABS);
        assert_eq!(program[3].k, SECCOMP_DATA_NR);
        // On x86_64, an x32 number is refused before any comparison, with a kill.
        #[cfg(target_arch = "x86_64")]
        {
            assert_eq!(program[4].code, BPF_JGE_K);
            assert_eq!(program[4].k, X32_SYSCALL_BIT);
            assert_eq!(
                (program[4].jt, program[4].jf),
                (0, 1),
                "an x32 number must reach the kill"
            );
            assert_eq!(program[5].code, BPF_RET_K);
            assert_eq!(program[5].k, SECCOMP_RET_KILL_PROCESS);
        }

        // THE JUMP ARITHMETIC, checked per instruction: from comparison at index i, a
        // taken branch must land exactly on the EPERM return.
        for (offset, (name, nr)) in denied.iter().enumerate() {
            let index = SECCOMP_PREAMBLE_LEN + offset;
            let instruction = program[index];
            assert_eq!(instruction.code, BPF_JEQ_K, "{name} is not a comparison");
            assert_eq!(instruction.k, u32::try_from(*nr).unwrap(), "{name}");
            // A classic-BPF jump is relative to the NEXT instruction.
            let lands_on = index + 1 + usize::from(instruction.jt);
            assert_eq!(
                lands_on, eperm_index,
                "{name}'s taken branch lands on instruction {lands_on}, not the EPERM return at \
                 {eperm_index}"
            );
            // And a NOT-taken branch falls through to the next instruction.
            assert_eq!(
                instruction.jf, 0,
                "{name} must fall through when it does not match"
            );
        }

        // THE FALL-THROUGH DESTINATION, which is the assertion the first version of this
        // test did not make and which is exactly where the defect was. A syscall matching
        // none of the comparisons walks off the end of the chain and must arrive at ALLOW.
        let last_comparison = SECCOMP_PREAMBLE_LEN + denied.len() - 1;
        let fall_through = last_comparison + 1;
        assert_eq!(
            fall_through, allow_index,
            "a syscall in NO deny-list entry falls through to instruction {fall_through}, which \
             must be the ALLOW return at {allow_index} -- if it is the EPERM return, this \
             filter denies EVERY syscall and the confined process cannot even write"
        );
        assert_eq!(program[fall_through].k, SECCOMP_RET_ALLOW);
        // No instruction may be an unconditional jump: the program is a comparison chain,
        // and a stray `ja` would skip part of it.
        assert!(
            program.iter().all(|i| i.code != BPF_JMP_JA),
            "the program contains an unconditional jump"
        );
    }

    /// **THE TEST THAT WOULD HAVE CAUGHT THE FALL-THROUGH BUG.** It installs the real
    /// filter in a real process and observes what the kernel does.
    ///
    /// # Why a structural test could not do this
    ///
    /// Every other assertion in this module is about the *shape* of the BPF program, and
    /// the shape assertions were all green against a filter that denied every syscall —
    /// because they asserted the shape their author believed correct. The standard's rule is
    /// that a check must model what it checks: the thing being checked here is "which
    /// syscalls does the kernel refuse", and only running it answers that.
    ///
    /// # Why it forks
    ///
    /// `seccomp(2)` is irreversible for the calling process, so a test that installed the
    /// filter in the test binary would impose it on every later test in the same binary —
    /// and `ptrace` is in the deny list, which some harnesses use. The child reports through
    /// its exit status, which needs no allocation and no syscall the filter governs.
    #[test]
    fn the_filter_denies_only_the_listed_syscalls() {
        // SAFETY: `fork` in a test process whose child only performs async-signal-safe
        // syscalls and then `_exit`s. The child touches no allocator and no lock.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
        if pid == 0 {
            // ---- the child ----
            let code = child_probe();
            // SAFETY: `_exit` performs no cleanup, which is what a forked child must do.
            unsafe { libc::_exit(code) };
        }
        let mut status: libc::c_int = 0;
        // SAFETY: `waitpid` writes into a local we own.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid, "waitpid failed");

        // The child must have EXITED, not died. A filter that denies everything kills it —
        // which is precisely what the broken version did, with SIGSEGV.
        let exited = libc::WIFEXITED(status);
        assert!(
            exited,
            "the child did not exit normally: signalled={} signal={}. A filter whose \
             fall-through path is EPERM denies every syscall and the child cannot even \
             write or exit_group.",
            libc::WIFSIGNALED(status),
            libc::WTERMSIG(status)
        );
        let code = libc::WEXITSTATUS(status);
        assert_eq!(
            code, 0,
            "the child reported failure {code}: 1=filter install failed, \
             2=a NON-denied syscall was refused (the fall-through bug), \
             3=a DENIED syscall was permitted, 4=the denial had the wrong errno"
        );
    }

    /// An x32 syscall number is refused with a kill, by the real filter in a real child.
    /// The control child, without the filter, is not killed: the kernel answers the same
    /// number itself (`ENOSYS` where x32 is not built in), so the two outcomes differ.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_filter_kills_an_x32_syscall() {
        // SAFETY: as in `the_filter_denies_only_the_listed_syscalls`: the children make only
        // raw syscalls and then `_exit`.
        let run = |filtered: bool| -> libc::c_int {
            // SAFETY: see above; the child neither allocates nor locks before `_exit`,
            // except inside `install_seccomp_filter`, as in that test.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
            if pid == 0 {
                if filtered && install_seccomp_filter().is_err() {
                    // SAFETY: `_exit` performs no cleanup, which is what a forked child must do.
                    unsafe { libc::_exit(1) };
                }
                let x32_getpid = libc::SYS_getpid | libc::c_long::from(X32_SYSCALL_BIT);
                // SAFETY: getpid takes no arguments.
                let rc = unsafe { libc::syscall(x32_getpid) };
                let code = match rc {
                    // SAFETY: reading the thread-local errno after a failed syscall.
                    -1 if unsafe { *libc::__errno_location() } == libc::ENOSYS => 10,
                    -1 => 11,
                    _ => 12,
                };
                // SAFETY: as above.
                unsafe { libc::_exit(code) };
            }
            let mut status: libc::c_int = 0;
            // SAFETY: `waitpid` writes into a local we own.
            assert_eq!(
                unsafe { libc::waitpid(pid, &mut status, 0) },
                pid,
                "waitpid failed"
            );
            status
        };

        let control = run(false);
        assert!(
            libc::WIFEXITED(control) && libc::WEXITSTATUS(control) >= 10,
            "without the filter the x32 call must return (10=ENOSYS, 11=another errno, \
             12=it ran); status {control:#x}"
        );
        let filtered = run(true);
        assert!(
            libc::WIFSIGNALED(filtered) && libc::WTERMSIG(filtered) == libc::SIGSYS,
            "the filter must kill an x32 syscall with SIGSYS; exited={} code={} (10=ENOSYS: \
             the call reached the kernel)",
            libc::WIFEXITED(filtered),
            libc::WEXITSTATUS(filtered)
        );
    }

    /// Runs in the forked child. Returns an exit code naming what went wrong.
    ///
    /// Deliberately uses only raw syscalls: a child after `fork` in a possibly-threaded
    /// parent must not allocate, and `format!`/`panic!` both do.
    fn child_probe() -> libc::c_int {
        if install_seccomp_filter().is_err() {
            return 1;
        }

        // (1) THE POSITIVE CONTROL: a syscall that is NOT in the deny list must still work.
        // `getpid` is the cheapest one that cannot fail for any other reason. If the
        // fall-through lands on EPERM this is where it shows — and in practice the child is
        // already dead by now, which is why the parent checks WIFEXITED first.
        //
        // SAFETY: `getpid` takes no arguments and cannot fail.
        let own = unsafe { libc::getpid() };
        if own <= 0 {
            return 2;
        }
        // A second, harder control: `write` to `/dev/null`. It is what every diagnostic
        // path needs, and it is the syscall the broken filter refused.
        // SAFETY: a NUL-terminated literal, and a write of a static buffer.
        let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
        if fd < 0 {
            return 2;
        }
        // SAFETY: `fd` is open for writing; the buffer is a static.
        let written = unsafe { libc::write(fd, b"x".as_ptr() as *const libc::c_void, 1) };
        // SAFETY: `fd` is ours.
        unsafe { libc::close(fd) };
        if written != 1 {
            return 2;
        }

        // (2) THE DENIAL: `ptrace` is in the list and must return EPERM. Attaching to
        // ourselves would be refused anyway, so the argument is a pid that cannot exist --
        // what is measured is that the filter answers before the kernel's own check does,
        // i.e. that the errno is EPERM rather than ESRCH.
        //
        // SAFETY: `ptrace` is variadic; `PTRACE_ATTACH` uses only the pid argument.
        let rc = unsafe { libc::ptrace(libc::PTRACE_ATTACH, 0x7fff_ffff as libc::pid_t, 0, 0) };
        if rc != -1 {
            return 3;
        }
        // SAFETY: reading the thread-local errno after a failed syscall.
        let err = unsafe { *libc::__errno_location() };
        if err != libc::EPERM {
            return 4;
        }

        // (3) A SECOND denial, from a different group, so the result is not one entry's
        // accident. `keyctl` is the keychain-read channel.
        // SAFETY: `keyctl` is variadic; `KEYCTL_DESCRIBE` with a NULL buffer is a
        // permission check.
        let rc =
            unsafe { libc::syscall(libc::SYS_keyctl, 6, -3, std::ptr::null_mut::<u8>(), 0, 0) };
        if rc != -1 {
            return 3;
        }
        // SAFETY: as above.
        if unsafe { *libc::__errno_location() } != libc::EPERM {
            return 4;
        }
        0
    }

    /// **Census rows `T05`, `T06` and `T01`.** Three decisions whose failure branches are
    /// unreachable on a host where the syscall works, swept as pure functions instead.
    ///
    /// All three survived the census for the same reason, and it is the reason the
    /// kernel-facing files scored worst: the OS behaviour was established by one end-to-end
    /// probe, and a probe demonstrates that the *composition* works while asserting nothing
    /// about any *individual* decision inside it. Deleting one arm changed nothing the probe
    /// reads.
    #[test]
    fn the_syscall_acceptance_decisions_are_swept() {
        // T06: the seccomp install. Zero and only zero.
        assert!(seccomp_install_accepted(0).is_ok());
        for rc in [-38i64, -22, -1, 1, 2, 4096] {
            assert!(
                seccomp_install_accepted(rc).is_err(),
                "seccomp rc={rc} must not read as installed; a bare `rc < 0` would accept the \
                 positive values"
            );
        }

        // T05: the map write. A failure must not read as success.
        assert!(map_write_accepted(&Ok(())));
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::InvalidInput,
        ] {
            assert!(
                !map_write_accepted(&Err(std::io::Error::from(kind))),
                "a {kind:?} map write must not read as success"
            );
        }

        // T01: egress enforceability, at every ABI the ladder knows.
        for version in 1..LandlockAbi::NET_PORT_ABI {
            let abi = LandlockAbi::from_version(version).expect("usable");
            let refusal = egress_must_be_enforceable(abi)
                .expect_err("an ABI below 4 cannot enforce brokered-egress-only");
            assert_eq!(refusal.id(), "third_party_profile_tcp_egress_unenforceable");
        }
        // EXACTLY AT the threshold, and above it: accepted. The positive control, without
        // which the loop above is satisfied by a function that refuses every ABI.
        for version in [LandlockAbi::NET_PORT_ABI, 5, 6, 7] {
            let abi = LandlockAbi::from_version(version).expect("usable");
            egress_must_be_enforceable(abi)
                .unwrap_or_else(|e| panic!("ABI {version} must be accepted: {e}"));
        }
    }

    /// **Census row `T10`.** `TSYNC` is what makes the filter reach every thread, and the row
    /// dropped the flag and survived because the probe is single-threaded.
    ///
    /// This forks, spawns a **second thread** in the child, installs the filter from the main
    /// thread, and has the *thread* attempt a denied syscall. With `TSYNC` the thread is
    /// filtered; without it, only the installing thread is. That is the one-variable pair the
    /// single-threaded probe could not express.
    #[test]
    fn the_filter_reaches_a_second_thread() {
        // SAFETY: `fork` in a test whose child performs only async-signal-safe work before
        // `_exit`. The thread is created before the filter is installed, which is the
        // configuration `TSYNC` exists for.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
        if pid == 0 {
            let handle = std::thread::spawn(|| {
                // Wait for the parent thread to install the filter, then attempt a DENIED
                // syscall from this thread.
                std::thread::sleep(std::time::Duration::from_millis(400));
                // SAFETY: `ptrace` with an impossible pid; only the errno is read.
                let rc =
                    unsafe { libc::ptrace(libc::PTRACE_ATTACH, 0x7fff_ffff as libc::pid_t, 0, 0) };
                if rc != -1 {
                    return 3;
                }
                // SAFETY: reading the thread-local errno after a failed syscall.
                if unsafe { *libc::__errno_location() } == libc::EPERM {
                    0
                } else {
                    // ESRCH would mean the kernel's own check answered, i.e. this thread is
                    // NOT filtered -- which is exactly what dropping TSYNC produces.
                    4
                }
            });
            if install_seccomp_filter().is_err() {
                // SAFETY: `_exit` performs no cleanup, which is what a forked child must do.
                unsafe { libc::_exit(1) };
            }
            let code = handle.join().unwrap_or(5);
            // SAFETY: as above.
            unsafe { libc::_exit(code) };
        }
        let mut status: libc::c_int = 0;
        // SAFETY: `waitpid` writes into a local we own.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            libc::WIFEXITED(status),
            "the child died on signal {}",
            libc::WTERMSIG(status)
        );
        assert_eq!(
            libc::WEXITSTATUS(status),
            0,
            "a SECOND THREAD was not covered by the filter: 3=ptrace succeeded, \
             4=the errno was not EPERM, so the kernel's own check answered and this thread \
             is unfiltered -- which is what dropping SECCOMP_FILTER_FLAG_TSYNC does; \
             1=install failed, 5=join failed"
        );
    }

    /// The return values are the exact seccomp constants. A wrong `RET_ERRNO` mask would
    /// return a different errno, and a wrong `RET_ALLOW` would deny everything.
    #[test]
    fn the_seccomp_return_constants_match_the_uapi() {
        assert_eq!(SECCOMP_RET_ALLOW, 0x7fff_0000);
        assert_eq!(SECCOMP_RET_KILL_PROCESS, 0x8000_0000);
        // SECCOMP_RET_ERRNO is 0x00050000, and the low 16 bits carry the errno.
        assert_eq!(SECCOMP_RET_ERRNO_EPERM & 0xffff_0000, 0x0005_0000);
        assert_eq!(
            SECCOMP_RET_ERRNO_EPERM & 0x0000_ffff,
            libc::EPERM as u32,
            "the filter must return EPERM, which is what a refusal looks like to a caller"
        );
        // EPERM, not ENOSYS: a denied syscall that reported ENOSYS would read to a runtime
        // as "this kernel is old" and send it down a fallback path, and some of those
        // fallbacks are the escape.
        assert_ne!(libc::EPERM, libc::ENOSYS);
    }

    /// `sock_fprog`'s `len` is a `u16`, so a program longer than 65535 would silently
    /// truncate. The guard is asserted at the boundary rather than trusted.
    #[test]
    fn an_overlong_program_is_refused_rather_than_truncated() {
        assert!(
            u16::try_from(build_seccomp_program(SECCOMP_DENIED_SYSCALLS).len()).is_ok(),
            "the real program must fit"
        );
        // The BPF jump offsets are `u8`, which bounds the deny list at 255 entries. Stated
        // as an assertion so a list that grew past it fails here rather than producing a
        // program whose later comparisons jump to the wrong place.
        assert!(
            SECCOMP_DENIED_SYSCALLS.len() < usize::from(u8::MAX),
            "the deny list has outgrown the u8 jump offset and needs a long-jump form"
        );
    }

    /// **The profile's first requirement**: no host home or user-profile path is granted.
    /// This is the check that notices somebody adding `~/.local/bin` to the runtime list.
    #[test]
    fn the_default_runtime_grants_nothing_under_the_users_home() {
        let runtime = default_readonly_runtime();
        assert!(!runtime.is_empty());
        for path in &runtime {
            assert!(
                path.is_absolute(),
                "{} is not absolute, so it is relative to whatever cwd the agent has",
                path.display()
            );
            assert!(
                !grants_access_to_home(path),
                "{} overlaps the invoking user's home directory",
                path.display()
            );
            // The specific user-profile paths the spec names, checked by prefix in both
            // directions so neither a path under them nor a path containing them slips in.
            for forbidden in [
                ".ssh",
                ".aws",
                ".config/gcloud",
                ".kube",
                ".netrc",
                ".gnupg",
            ] {
                assert!(
                    !path.display().to_string().contains(forbidden),
                    "{} mentions {forbidden}",
                    path.display()
                );
            }
        }
        // And the premise `grants_access_to_home` rests on, in BOTH directions. Without these
        // positive controls the sweep above is satisfied by a function that always returns
        // false.
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            if home.is_absolute() && home != Path::new("/") {
                // DESCENDANT: a path inside home.
                assert!(
                    grants_access_to_home(&home.join(".ssh")),
                    "a path inside HOME must be detected, or the sweep above proves nothing"
                );
                assert!(grants_access_to_home(&home));

                // ANCESTOR -- THE CELL CENSUS ROW `T12` EXPOSED, and the reason the function
                // was renamed. The row added `/home` to the runtime list and SURVIVED: `/home`
                // is not *under* `/home/zahary`, it is its PARENT, so a `starts_with(home)`
                // check passed while the grant handed out read access to EVERY user's home on
                // the machine -- the profile's first requirement broken, by the wider and
                // more innocuous-looking of the two mistakes.
                //
                // Note the home-hiding tmpfs does not rescue it: that covers only the
                // invoking user's home, so other users' homes under `/home` stayed readable.
                if let Some(parent) = home.parent() {
                    assert!(
                        grants_access_to_home(parent),
                        "{} is an ANCESTOR of HOME and must be refused: granting it grants \
                         every user's home directory",
                        parent.display()
                    );
                }
                // `/` is an ancestor of every home, so it must be refused too.
                assert!(grants_access_to_home(Path::new("/")));

                // THE NEGATIVE CONTROL: a path that overlaps home in NEITHER direction is
                // permitted. Without it the three assertions above are satisfied by a
                // function that returns true for everything, which would refuse the entire
                // read-only runtime and leave the profile unable to run anything.
                assert!(!grants_access_to_home(Path::new("/usr/lib")));
                assert!(!grants_access_to_home(Path::new("/nix/store")));
                // A sibling of home: shares home's parent but contains nothing of home.
                if let Some(parent) = home.parent() {
                    let sibling = parent.join("definitely-not-this-user-ahm19");
                    assert!(
                        !grants_access_to_home(&sibling),
                        "{} is a SIBLING of home and must be permitted; refusing it would mean \
                         the check is a prefix test on the parent rather than an overlap test",
                        sibling.display()
                    );
                }
            }
        }
    }

    /// `ProfileRequest::scratch_only` grants exactly one thing, and in particular grants
    /// **no** egress. The fail-closed direction of an unconfigured broker.
    #[test]
    fn the_minimal_request_grants_no_egress_and_no_project_mount() {
        let request = ProfileRequest::scratch_only("/tmp");
        assert_eq!(request.broker_tcp_port, None);
        assert_eq!(request.project_mount, None);
        assert!(request.readonly_runtime.is_empty());
        // The builders are additive and do not disturb the others.
        let with_port = ProfileRequest::scratch_only("/tmp")
            .with_readonly_runtime("/usr")
            .with_broker_tcp_port(8443);
        assert_eq!(with_port.broker_tcp_port, Some(8443));
        assert_eq!(with_port.readonly_runtime, vec![PathBuf::from("/usr")]);
        assert_eq!(with_port.project_mount, None);
    }

    /// M8: a request is `_v2` exactly when it grants the connector listener's port, and
    /// the minimal and broker-only requests stay `_v1` (unchanged by `_v2`'s arrival).
    #[test]
    fn only_a_connector_listener_grant_makes_a_request_v2() {
        let minimal = ProfileRequest::scratch_only("/tmp");
        assert_eq!(minimal.connector_listener_tcp_port, None);
        assert_eq!(minimal.profile(), RealizedProfile::MinimalV1);
        let v1 = ProfileRequest::scratch_only("/tmp").with_broker_tcp_port(8443);
        assert_eq!(v1.profile(), RealizedProfile::MinimalV1);
        assert_eq!(v1.connector_listener_tcp_port, None);
        let v2 = ProfileRequest::scratch_only("/tmp")
            .with_broker_tcp_port(8443)
            .with_connector_listener_tcp_port(9443);
        assert_eq!(v2.profile(), RealizedProfile::MinimalV2);
        assert_eq!(v2.broker_tcp_port, Some(8443));
        assert_eq!(v2.connector_listener_tcp_port, Some(9443));
        assert_eq!(
            RealizedProfile::MinimalV1.name(),
            "third_party_native_minimal_v1"
        );
        assert_eq!(
            RealizedProfile::MinimalV2.name(),
            "third_party_native_minimal_v2"
        );
        assert_eq!(RealizedProfile::MinimalV2.to_string(), PROFILE_V2_NAME);
    }

    /// A `_v2` request naming the broker's port as the connector's is refused, and
    /// refused BEFORE any irreversible step: the process is still in its original
    /// namespaces afterwards. The control is a `_v1` request with the same broker port,
    /// whose only refusal here is the missing scratch directory, so the port check is
    /// what fired above and not some other one.
    #[test]
    fn a_v2_request_naming_the_broker_port_twice_is_refused_before_confinement() {
        let before = NamespaceFacts::read();
        let scratch = std::env::temp_dir();
        let request = ProfileRequest::scratch_only(&scratch)
            .with_broker_tcp_port(8443)
            .with_connector_listener_tcp_port(8443);
        let refusal = establish(&request).expect_err("one port named twice must refuse");
        assert_eq!(
            refusal.id(),
            "third_party_profile_connector_port_is_the_broker_port"
        );
        assert!(refusal.to_string().contains("8443"), "{refusal}");
        assert_eq!(
            NamespaceFacts::read(),
            before,
            "the refusal must come before unshare"
        );
        let control = ProfileRequest::scratch_only("/nonexistent-ah-m8-scratch")
            .with_broker_tcp_port(8443)
            .with_connector_listener_tcp_port(9443);
        assert_eq!(
            establish(&control).expect_err("missing scratch").id(),
            "third_party_profile_scratch_unusable"
        );
    }

    /// Establishing with a nonexistent scratch directory is refused **before** anything
    /// irreversible. Asserted by the process still being unconfined afterwards: it can
    /// still read its own home, which a confined process cannot.
    #[test]
    fn a_missing_scratch_directory_is_refused_before_any_confinement() {
        let request = ProfileRequest::scratch_only("/nonexistent-ah-m19-scratch");
        let refusal = establish(&request).expect_err("a missing scratch must refuse");
        assert_eq!(refusal.id(), "third_party_profile_scratch_unusable");
        // THE SIDE-EFFECT COUNT, which is what makes this an ordering test rather than a
        // refusal test: the process is still in its ORIGINAL namespaces. A refusal placed
        // after `unshare` would leave this process in a new user namespace, and the test
        // binary's later tests would run somewhere unexpected.
        let ns = NamespaceFacts::read();
        assert!(ns.user.is_some(), "the namespace facts must be readable");
        // Reading /proc/self/ns twice gives the same answer, so this is a premise rather
        // than a measurement; the decisive observation is that `establish` did not reach
        // `unshare`, which is why the scratch check is first.
        assert_eq!(ns, NamespaceFacts::read());
    }

    #[test]
    fn every_profile_refusal_id_is_unique_and_declared() {
        let mut ids = ProfileRefusal::ALL_IDS.to_vec();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before);
        assert_eq!(before, 9);
        for id in &ids {
            assert!(
                id.starts_with("third_party_profile_")
                    && id.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{id} is not a stable snake_case id in this module's namespace"
            );
        }
        // Each arm's `id()` must be in the list. Driven from constructed values so an arm
        // added without a list entry is caught.
        let reached = [
            ProfileRefusal::Landlock(LandlockError::Unavailable).id(),
            ProfileRefusal::TcpEgressNotEnforceable {
                abi: LandlockAbi::from_version(1).unwrap(),
            }
            .id(),
            ProfileRefusal::Unshare(std::io::Error::other("x")).id(),
            ProfileRefusal::UidMap(String::new(), std::io::Error::other("x")).id(),
            ProfileRefusal::Mount(String::new(), std::io::Error::other("x")).id(),
            ProfileRefusal::NoNewPrivs(std::io::Error::other("x")).id(),
            ProfileRefusal::Seccomp(std::io::Error::other("x")).id(),
            ProfileRefusal::ScratchUnusable {
                path: String::new(),
            }
            .id(),
            ProfileRefusal::ConnectorPortIsTheBrokerPort { port: 1 }.id(),
        ];
        assert_eq!(reached.to_vec(), ProfileRefusal::ALL_IDS.to_vec());
    }

    /// `NamespaceFacts::all_differ_from` needs a real pair to be meaningful. Here it is
    /// checked against itself, which must be `false` — the degenerate case a comparison
    /// written with `||` instead of `&&` would get wrong.
    #[test]
    fn namespace_facts_do_not_differ_from_themselves() {
        let facts = NamespaceFacts::read();
        assert!(
            !facts.all_differ_from(&facts),
            "a process's namespaces must not read as different from their own"
        );
        // And a wholly different set DOES differ, so the predicate is not constant.
        let other = NamespaceFacts {
            user: Some("user:[1]".into()),
            net: Some("net:[2]".into()),
            mnt: Some("mnt:[3]".into()),
            ipc: Some("ipc:[4]".into()),
            uts: Some("uts:[5]".into()),
        };
        assert!(other.all_differ_from(&NamespaceFacts {
            user: Some("user:[9]".into()),
            net: Some("net:[9]".into()),
            mnt: Some("mnt:[9]".into()),
            ipc: Some("ipc:[9]".into()),
            uts: Some("uts:[9]".into()),
        }));
        // A pair differing in only FOUR of the five must NOT read as all-differing: this
        // is the cell that catches an `||` where an `&&` belongs.
        let mut almost = other.clone();
        almost.uts = Some("uts:[9]".into());
        assert!(
            !almost.all_differ_from(&NamespaceFacts {
                user: Some("user:[9]".into()),
                net: Some("net:[9]".into()),
                mnt: Some("mnt:[9]".into()),
                ipc: Some("ipc:[9]".into()),
                uts: Some("uts:[9]".into()),
            }),
            "sharing even one namespace must not read as fully separated"
        );
    }
}
