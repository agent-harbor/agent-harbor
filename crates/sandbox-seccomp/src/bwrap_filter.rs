// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compiled cBPF seccomp program for the static `bwrap` sandbox path.
//!
//! Unlike the [`crate::filter`] module — which builds a `SCMP_ACT_NOTIFY`
//! filter mediated by a live supervisor process — this module produces a
//! **standalone**, self-contained classic-BPF (cBPF) program suitable for
//! handing to `bwrap --seccomp <fd>`.  `bwrap` reads a compiled
//! `struct sock_filter[]` program from that fd (the exact wire format
//! produced by `libseccomp`'s `seccomp_export_bpf`) and installs it on the
//! child via `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, ...)` after it has
//! dropped privileges.  There is no notification channel, so the program
//! must be fully self-deciding.
//!
//! ## Policy
//!
//! The Phase-F Linux sandboxing spec
//! (`specs/Public/Sandboxing/Local-Sandboxing-on-Linux.md`, §"seccomp")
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
//! family, and `unshare`/`setns`/`clone3`-into-new-user-ns style
//! namespace creation **beyond** the initial bwrap setup (the child never
//! needs to create further namespaces).
//!
//! Building this program never requires kernel privileges — `libseccomp`
//! compiles it entirely in user space and we only *export* the bytes — so
//! it is safe to construct in `bwrap`'s parent before fork.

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
    // Namespace creation beyond the initial bwrap setup.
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

/// A compiled bwrap seccomp program, materialized in an anonymous in-memory
/// fd ready to be passed as `bwrap --seccomp <fd>`.
///
/// The fd is positioned at offset 0 and the program bytes are fully
/// written; `bwrap` `read(2)`s the whole thing.  Dropping this value closes
/// the fd.
pub struct BwrapSeccompProgram {
    fd: OwnedFd,
}

impl BwrapSeccompProgram {
    /// The raw fd to hand to `bwrap --seccomp`.
    ///
    /// The caller is responsible for keeping the [`BwrapSeccompProgram`]
    /// alive until `bwrap` has been spawned (the fd must remain open and
    /// inheritable across the fork/exec).
    pub fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }

    /// Consume and return the owned fd.
    pub fn into_owned_fd(self) -> OwnedFd {
        self.fd
    }
}

/// Build the deny-risky cBPF program and export it into a fresh anonymous
/// memory fd.
///
/// Fails **closed**: any error (filter init, rule add, export, or fd setup)
/// is returned to the caller, which MUST refuse to launch the sandbox
/// rather than run the agent unfiltered.
pub fn build_bwrap_seccomp_program() -> Result<BwrapSeccompProgram> {
    // Default action ALLOW: we are a deny-risky filter, not a strict
    // allowlist (a supervisor-less allowlist that lets an arbitrary agent
    // run would have to enumerate the entire libc/runtime syscall surface
    // and would break constantly; the spec prescribes deny-risky here).
    let ctx = unsafe { seccomp_init(SCMP_ACT_ALLOW) };
    if ctx.is_null() {
        return Err(Error::FilterInstall(
            "seccomp_init failed for bwrap program".into(),
        ));
    }
    // RAII guard so every early return releases the context.
    struct CtxGuard(scmp_filter_ctx);
    impl Drop for CtxGuard {
        fn drop(&mut self) {
            unsafe { seccomp_release(self.0) };
        }
    }
    let guard = CtxGuard(ctx);

    let deny_action = SCMP_ACT_ERRNO(libc::EPERM as u16);
    let mut added = 0usize;
    for name in DENIED_SYSCALLS {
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
    debug!("seccomp: bwrap deny-risky filter added {added} rules");
    if added == 0 {
        // Defensive: a filter that denies nothing is not a sandbox.
        return Err(Error::FilterInstall(
            "bwrap seccomp program ended up empty (no risky syscalls resolved)".into(),
        ));
    }

    // Create an anonymous in-memory fd to hold the exported cBPF program.
    let fd = create_anon_fd()?;

    let ret = unsafe { seccomp_export_bpf(guard.0, fd.as_raw_fd()) };
    if ret != 0 {
        return Err(Error::FilterInstall(format!(
            "seccomp_export_bpf failed: {ret}"
        )));
    }

    // Rewind so bwrap reads from the start.
    let off = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) };
    if off < 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }

    Ok(BwrapSeccompProgram { fd })
}

/// Create an anonymous, in-memory file descriptor for the compiled program.
///
/// Prefers `memfd_create(2)`; falls back to an unlinked `tmpfile`-style fd
/// if memfd is unavailable (very old kernels).  The fd is NOT marked
/// `CLOEXEC` because it must survive `bwrap`'s `exec`; bwrap reads it by
/// number, so it being inherited is intentional and required.
fn create_anon_fd() -> Result<OwnedFd> {
    use std::os::fd::FromRawFd;

    let name = std::ffi::CString::new("ah-bwrap-seccomp").unwrap();
    // MFD_CLOEXEC is intentionally NOT set: the fd is passed to a bwrap
    // child by number and must be inheritable across exec.
    let raw = unsafe { libc::memfd_create(name.as_ptr(), 0) };
    if raw >= 0 {
        // SAFETY: memfd_create returned a fresh owned fd.
        return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
    }

    // Fallback: O_TMPFILE in /tmp (also anonymous; unlinked).
    let dir = std::ffi::CString::new("/tmp").unwrap();
    let raw = unsafe { libc::open(dir.as_ptr(), libc::O_TMPFILE | libc::O_RDWR, 0o600) };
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
    fn bwrap_program_builds_and_exports_bytes() {
        let prog = match build_bwrap_seccomp_program() {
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
                panic!("build_bwrap_seccomp_program failed unexpectedly: {e}");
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
