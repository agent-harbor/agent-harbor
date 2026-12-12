// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test network for the sandbox-core integration tests whose sandboxes
//! reach a network (each includes this file with
//! `#[path = "support/test_network.rs"] mod test_network;`).
//!
//! slirp4netns gives a sandbox its internet access from the launcher's
//! network namespace, and since SEC-464 it refuses the host's loopback,
//! the host's own addresses, link-local and cloud metadata addresses and the
//! host's LAN, every on-link prefix in whatever range
//! (`src/process/slirp4netns_host_reach.rs`). A test whose sandbox
//! must reach a listener therefore cannot bind that listener to one of the
//! machine's own addresses: [`TestNetwork`] gives it a "host" network
//! namespace, where the launch runs slirp4netns's host side, and a router
//! behind it with public addresses (and the metadata and LAN addresses a
//! test of the refusals needs):
//!
//! ```text
//!   host (the calling thread)                router
//!   lo   127.0.0.1                          lo   203.0.113.2/32, 203.0.113.3/32  (public)
//!   ah0  192.168.77.1/24  ------ veth ----- ah1  192.168.77.2/24                (LAN)
//!        198.51.100.1/24                         198.51.100.2/24      (LAN, public space)
//!        fd77::1/64                              fd77::2/64
//!        2001:db8:77::1/64                       2001:db8:77::2/64   (LAN, global unicast)
//!   default via 192.168.77.2 (fd77::2)      lo   169.254.169.254/32, fd00:ec2::254/128
//! ```
//!
//! The IPv6 half exists only on a kernel with IPv6 ([`ipv6_available`]).
//! Nothing of the machine's own network is touched: both namespaces are new,
//! and both go away with the last thread and socket in them. Making them
//! needs `CAP_SYS_ADMIN` and `CAP_NET_ADMIN` (root, in practice:
//! [`can_make_network_namespaces`]) and `ip` from iproute2.

// Each including test uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs::File;
use std::marker::PhantomData;
use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
use std::os::fd::{AsFd as _, OwnedFd};

use ah_process_output::ReliableOutput as _;
use nix::sched::{CloneFlags, setns, unshare};

/// The host's address on the test network's LAN.
pub const HOST_LAN_V4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
/// The router's address on the LAN: another host of the host's LAN.
pub const LAN_PEER_V4: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 2);
/// The host's and the router's addresses on a second prefix of the same
/// link, numbered in public space (TEST-NET-2, RFC 5737) as a cloud or
/// campus LAN can be: no private range holds the router's, but it is
/// on-link, so it is the host's LAN all the same.
pub const HOST_ONLINK_V4: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
pub const ONLINK_PEER_V4: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 2);
/// The same in IPv6 global unicast space (the documentation prefix,
/// RFC 3849).
pub const HOST_ONLINK_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0x77, 0, 0, 0, 0, 1);
pub const ONLINK_PEER_V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0x77, 0, 0, 0, 0, 2);
/// Two public addresses beyond the router (TEST-NET-3, RFC 5737): what a
/// sandbox's ordinary egress reaches.
pub const PUBLIC_V4: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 2);
pub const PUBLIC_V4_B: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 3);
/// The cloud metadata service, IPv4 and IPv6 (AWS's `fd00:ec2::254`), which
/// the router answers for.
pub const METADATA_V4: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);
pub const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);

/// The calling thread's place in the test network (see the module docs):
/// made by [`TestNetwork::enter`], which moves the calling thread into the
/// network's host; dropping it moves the thread back into the network
/// namespace it had. A process the thread starts while it holds this (a
/// launch, `curl`, `ip`) starts in the host.
pub struct TestNetwork {
    /// The calling thread's network namespace before [`TestNetwork::enter`].
    original: OwnedFd,
    /// The router's network namespace.
    router: OwnedFd,
    ipv6: bool,
    /// The guard belongs to the thread whose namespace it changed.
    _thread_bound: PhantomData<*const ()>,
}

impl TestNetwork {
    /// Make the test network and move the calling thread into its host.
    pub fn enter() -> Result<Self, String> {
        let ipv6 = ipv6_available();
        let original = namespace_of_this_thread()?;

        // The router: a thread in a network namespace of its own, which waits
        // for the host to give it its end of the veth and then configures it.
        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        let (veth_tx, veth_rx) = std::sync::mpsc::channel::<()>();
        let router = std::thread::spawn(move || -> Result<OwnedFd, String> {
            unshare(CloneFlags::CLONE_NEWNET).map_err(|e| format!("unshare the router: {e}"))?;
            let namespace = namespace_of_this_thread()?;
            // SAFETY: plain system call.
            let tid = unsafe { nix::libc::gettid() };
            tid_tx.send(tid).map_err(|e| e.to_string())?;
            veth_rx.recv().map_err(|_| "the host made no veth".to_string())?;
            ip(&["link", "set", "lo", "up"])?;
            ip(&["addr", "add", &format!("{LAN_PEER_V4}/24"), "dev", "ah1"])?;
            ip(&["addr", "add", &format!("{ONLINK_PEER_V4}/24"), "dev", "ah1"])?;
            for address in [PUBLIC_V4, PUBLIC_V4_B, METADATA_V4] {
                ip(&["addr", "add", &format!("{address}/32"), "dev", "lo"])?;
            }
            if ipv6 {
                ip(&["-6", "addr", "add", "fd77::2/64", "dev", "ah1", "nodad"])?;
                ip(&[
                    "-6",
                    "addr",
                    "add",
                    &format!("{ONLINK_PEER_V6}/64"),
                    "dev",
                    "ah1",
                    "nodad",
                ])?;
                ip(&[
                    "-6",
                    "addr",
                    "add",
                    &format!("{METADATA_V6}/128"),
                    "dev",
                    "lo",
                    "nodad",
                ])?;
            }
            ip(&["link", "set", "ah1", "up"])?;
            Ok(namespace)
        });
        let tid = match tid_rx.recv() {
            Ok(tid) => tid.to_string(),
            Err(_) => {
                return Err(match router.join() {
                    Ok(Err(e)) => e,
                    _ => "the router did not start".to_string(),
                });
            }
        };

        // The host: this thread, from here on in a namespace of its own until
        // the guard drops (or this fails, when it goes back at once).
        unshare(CloneFlags::CLONE_NEWNET).map_err(|e| format!("unshare the host: {e}"))?;
        let configure_host = || -> Result<OwnedFd, String> {
            ip(&["link", "set", "lo", "up"])?;
            ip(&[
                "link", "add", "ah0", "type", "veth", "peer", "name", "ah1", "netns", &tid,
            ])?;
            ip(&["addr", "add", &format!("{HOST_LAN_V4}/24"), "dev", "ah0"])?;
            ip(&["addr", "add", &format!("{HOST_ONLINK_V4}/24"), "dev", "ah0"])?;
            if ipv6 {
                ip(&["-6", "addr", "add", "fd77::1/64", "dev", "ah0", "nodad"])?;
                ip(&[
                    "-6",
                    "addr",
                    "add",
                    &format!("{HOST_ONLINK_V6}/64"),
                    "dev",
                    "ah0",
                    "nodad",
                ])?;
            }
            ip(&["link", "set", "ah0", "up"])?;
            veth_tx.send(()).map_err(|e| e.to_string())?;
            let router = router.join().map_err(|_| "the router panicked".to_string())??;
            ip(&["route", "add", "default", "via", &LAN_PEER_V4.to_string()])?;
            if ipv6 {
                ip(&["-6", "route", "add", "default", "via", "fd77::2"])?;
            }
            Ok(router)
        };
        match configure_host() {
            Ok(router) => Ok(Self {
                original,
                router,
                ipv6,
                _thread_bound: PhantomData,
            }),
            Err(e) => {
                // Dropping `veth_tx` (if unsent) ends the router thread.
                let _ = setns(original.as_fd(), CloneFlags::CLONE_NEWNET);
                Err(e)
            }
        }
    }

    /// Whether the test network has its IPv6 half.
    pub fn ipv6(&self) -> bool {
        self.ipv6
    }

    /// Run `f` on a thread in the router's network namespace: a socket `f`
    /// binds there (a listener on [`PUBLIC_V4`], say) stays there, wherever
    /// it is used from afterwards.
    pub fn in_router<R: Send>(&self, f: impl FnOnce() -> R + Send) -> Result<R, String> {
        let router = self.router.as_fd();
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    setns(router, CloneFlags::CLONE_NEWNET)
                        .map_err(|e| format!("enter the router: {e}"))?;
                    Ok(f())
                })
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}

impl Drop for TestNetwork {
    fn drop(&mut self) {
        // Back to the namespace the thread had, so whatever runs on this
        // thread next (another test, with one test thread) runs there.
        let _ = setns(self.original.as_fd(), CloneFlags::CLONE_NEWNET);
    }
}

/// The calling thread's network namespace.
fn namespace_of_this_thread() -> Result<OwnedFd, String> {
    File::open("/proc/thread-self/ns/net")
        .map(OwnedFd::from)
        .map_err(|e| format!("open /proc/thread-self/ns/net: {e}"))
}

/// Whether this kernel has IPv6 (a kernel booted with `ipv6.disable=1` has
/// no `AF_INET6` at all, so nothing can reach an IPv6 address from it).
pub fn ipv6_available() -> bool {
    UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).is_ok()
}

/// Whether this process may make network namespaces (root, in practice).
pub fn can_make_network_namespaces() -> bool {
    std::thread::spawn(|| unshare(CloneFlags::CLONE_NEWNET).is_ok())
        .join()
        .unwrap_or(false)
}

/// Run `ip` with `args`, in the network namespace of the calling thread.
pub fn ip(args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("ip")
        .args(args)
        .reliable_output()
        .map_err(|e| format!("ip {args:?}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "ip {args:?}: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}
