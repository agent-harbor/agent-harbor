// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Confine the in-netns filtering DNS resolver (EX8b) to the one capability
//! it needs.
//!
//! The resolver is forked from the root of the sandbox's user namespace
//! before that process hardens itself for the workload
//! (`ProcessManager::harden_capabilities`, then `NO_NEW_PRIVS`). It used to
//! keep everything it inherited, for the whole session: the full capability
//! set of the user namespace, a full bounding set and no `NO_NEW_PRIVS`. It
//! needs `CAP_NET_ADMIN` alone, for the firewall mark on its upstream sockets
//! (`SO_MARK`) and for the `nft add element` it runs (EG4, through the
//! ambient set of that child only). It binds its port before this runs, so
//! it does not need `CAP_NET_BIND_SERVICE` either.
//!
//! [`confine_to_net_admin`] leaves the calling thread with:
//! - `CAP_NET_ADMIN` as its only permitted and effective capability;
//! - an empty inheritable and ambient set;
//! - a bounding set of `CAP_NET_ADMIN` alone, so no `execve` can grant more;
//! - `NO_NEW_PRIVS`, so no set-user-ID or file-capability program gains
//!   anything.
//!
//! It then reads all of that back and fails if any of it does not hold.
//! Every step fails closed. The resolver then exits before it signals
//! readiness, and the launch aborts instead of running with an unconfined
//! resolver.
//!
//! The securebits are left alone. They matter on a UID change or an `execve`
//! as root, and the resolver never changes UID. As root, an `execve` grants
//! at most the bounding set, which is `CAP_NET_ADMIN` alone here. The ambient
//! raise `nft` needs under a non-root UID map must stay possible, which
//! `SECBIT_NO_CAP_AMBIENT_RAISE` would forbid.
//!
//! Capabilities, the bounding set and `NO_NEW_PRIVS` are per thread, so this
//! must run before the resolver starts any thread. Threads created later
//! inherit them.
//!
//! See <https://man7.org/linux/man-pages/man7/capabilities.7.html> and
//! <https://www.kernel.org/doc/html/latest/userspace-api/no_new_privs.html>.

use nix::libc;

use super::{CapData, capget_self};

/// `CAP_NET_ADMIN` from `<linux/capability.h>`.
pub(crate) const CAP_NET_ADMIN: u32 = 12;

/// `CAP_NET_ADMIN` as a bit of the first capability word.
const NET_ADMIN_BIT: u32 = 1 << CAP_NET_ADMIN;

/// Confine the calling thread to `CAP_NET_ADMIN` under `NO_NEW_PRIVS` (see
/// the module documentation). Must run before any other thread starts.
pub(crate) fn confine_to_net_admin() -> std::io::Result<()> {
    let refused = |what: &str, error: std::io::Error| {
        std::io::Error::new(
            error.kind(),
            format!("cannot confine the filtering DNS resolver: {what}: {error}"),
        )
    };

    // The capability must be there to keep: without it the resolver cannot
    // mark its upstream sockets or admit addresses, and something is wrong.
    let (_, before) = capget_self().map_err(|e| refused("capget", e))?;
    if before[0].permitted & NET_ADMIN_BIT == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "cannot confine the filtering DNS resolver: CAP_NET_ADMIN is not in its \
             permitted set",
        ));
    }

    // 1. The bounding set (needs CAP_SETPCAP, still held as the namespace's
    //    root): drop everything but CAP_NET_ADMIN. The kernel's last
    //    capability ends the walk (PR_CAPBSET_READ fails with EINVAL past it).
    for cap in 0..64u32 {
        if cap == CAP_NET_ADMIN {
            continue;
        }
        // SAFETY: plain prctl reads and writes of this thread's bounding set.
        let present = unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap as libc::c_ulong, 0, 0, 0) };
        if present < 0 {
            break;
        }
        if present == 1
            && unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) } != 0
        {
            return Err(refused(
                &format!("dropping capability {cap} from the bounding set"),
                std::io::Error::last_os_error(),
            ));
        }
    }

    // 2. The ambient set: empty. EINVAL means a kernel before 4.3, which has
    //    none to clear.
    // SAFETY: plain prctl on this thread with constant arguments.
    let cleared = unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            0,
            0,
            0,
        )
    };
    if cleared != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINVAL) {
            return Err(refused("clearing the ambient set", error));
        }
    }

    // 3. Permitted and effective: CAP_NET_ADMIN alone; inheritable: empty
    //    (the `nft` child adds CAP_NET_ADMIN to its own copy before raising
    //    it into its ambient set, see `raise_net_admin_ambient`).
    let (mut header, _) = capget_self().map_err(|e| refused("capget", e))?;
    let only_net_admin = [
        CapData {
            effective: NET_ADMIN_BIT,
            permitted: NET_ADMIN_BIT,
            inheritable: 0,
        },
        CapData::default(),
    ];
    // SAFETY: capset reads one header and two data words, which is what both
    // pointers point at.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_capset,
            &mut header as *mut super::CapHeader,
            only_net_admin.as_ptr(),
        )
    };
    if rc != 0 {
        return Err(refused("capset", std::io::Error::last_os_error()));
    }

    // 4. NO_NEW_PRIVS.
    // SAFETY: plain prctl on this thread with constant arguments.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(refused(
            "PR_SET_NO_NEW_PRIVS",
            std::io::Error::last_os_error(),
        ));
    }

    verify_confined().map_err(|why| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("cannot confine the filtering DNS resolver: {why}"),
        )
    })
}

/// Read the calling thread's state back and say what, if anything, is more
/// than [`confine_to_net_admin`] leaves.
fn verify_confined() -> Result<(), String> {
    let (_, data) = capget_self().map_err(|e| format!("capget: {e}"))?;
    let expected = [(NET_ADMIN_BIT, NET_ADMIN_BIT, 0), (0, 0, 0)];
    for (word, (effective, permitted, inheritable)) in data.iter().zip(expected) {
        if (word.effective, word.permitted, word.inheritable) != (effective, permitted, inheritable)
        {
            return Err(format!(
                "capabilities are {data:?} after the capset, not CAP_NET_ADMIN alone"
            ));
        }
    }
    for cap in 0..64u32 {
        // SAFETY: plain prctl reads of this thread's sets.
        let bounded = unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap as libc::c_ulong, 0, 0, 0) };
        if bounded < 0 {
            break;
        }
        if bounded == 1 && cap != CAP_NET_ADMIN {
            return Err(format!("capability {cap} is still in the bounding set"));
        }
        let ambient = unsafe {
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_IS_SET as libc::c_ulong,
                cap as libc::c_ulong,
                0,
                0,
            )
        };
        if ambient == 1 {
            return Err(format!("capability {cap} is still in the ambient set"));
        }
    }
    // SAFETY: plain prctl read of this thread's flag.
    if unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) } != 1 {
        return Err("NO_NEW_PRIVS is not set".to_string());
    }
    Ok(())
}
