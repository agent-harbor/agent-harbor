// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detecting whether this process may read another process's task port.
//!
//! Register-level stack reading on macOS (`task_threads` +
//! `thread_get_state` + `mach_vm_read_overwrite`) needs the target's task
//! port, which `task_for_pid` only hands out to root or to a binary signed
//! with the [debugger entitlement] — and, under System Integrity Protection,
//! only for targets that allow it. The probe asks for the port and gives it
//! straight back; it changes nothing in the target.
//!
//! Agent Harbor does not ship entitled binaries, so in practice the probe
//! answers `false` and L2 runs on `sample(1)` — a degraded path the evidence
//! bundle records as such (`specs/Agent-Anti-Halting.md` § "macOS Degraded
//! Mode").
//!
//! [debugger entitlement]: https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger

#![allow(non_upper_case_globals)]

type MachPort = libc::c_uint;
type KernReturn = libc::c_int;

const KERN_SUCCESS: KernReturn = 0;

unsafe extern "C" {
    /// The caller's own task port (what the `mach_task_self()` macro reads).
    static mach_task_self_: MachPort;
    /// <https://developer.apple.com/documentation/kernel/1402392-task_for_pid>
    fn task_for_pid(target: MachPort, pid: libc::c_int, task: *mut MachPort) -> KernReturn;
    /// Releases a send right obtained from `task_for_pid`.
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
}

/// Whether `task_for_pid(pid)` succeeds for this process — i.e. whether
/// entitled (register-level) stack reading would be possible.
pub fn task_port_available(pid: u32) -> bool {
    let Ok(cpid) = libc::c_int::try_from(pid) else {
        return false;
    };
    let mut task: MachPort = 0;
    // SAFETY: `mach_task_self_` is initialised by libSystem before `main`;
    // `task` is a valid out-pointer.
    let rc = unsafe { task_for_pid(mach_task_self_, cpid, &mut task) };
    if rc != KERN_SUCCESS {
        return false;
    }
    // SAFETY: `task` is a send right this function now owns.
    unsafe {
        let _ = mach_port_deallocate(mach_task_self_, task);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An unprivileged, unentitled process is refused the task port of a
    /// child it spawned — the reason macOS L2 falls back to `sample(1)`.
    #[test]
    fn test_entitlement_detection() {
        // SAFETY: plain getter.
        let root = unsafe { libc::geteuid() } == 0;
        let mut child =
            std::process::Command::new("/bin/sleep").arg("30").spawn().expect("spawn sleep");
        let available = task_port_available(child.id());
        let _ = child.kill();
        let _ = child.wait();
        // Root may or may not be granted the port (SIP still protects
        // platform binaries); an unprivileged test binary never is.
        assert!(
            root || !available,
            "an unentitled, unprivileged process was handed a task port"
        );
        assert!(!task_port_available(u32::MAX));
    }
}
