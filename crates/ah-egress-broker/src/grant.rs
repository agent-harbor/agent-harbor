// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grant application: the egress analog of the sudo broker's
//! `session_store.record` + `sudo -v`.
//!
//! When a domain request is approved, the broker must actually **open egress**
//! to the host. It does so by sending an
//! [`AddHost`](sandbox_proto::ResolverControlMessage::AddHost)
//! control message to the in-netns filtering resolver, which widens its running
//! allowlist so the guest's next lookup of the host forwards upstream and
//! populates the nftables dynamic set — the connection then succeeds.
//!
//! The channel to the resolver is a **capability**: it is an inherited fd (one
//! end of a `socketpair` created by the trusted launcher) that the guest never
//! holds, so only the broker/supervisor can apply a grant. This is why no
//! peer-cred check is needed on the resolver side — reachability *is* the
//! authorization, and the guest cannot reach it.
//!
//! The [`EgressGrantSink`] trait itself lives in `ah-sudo-broker` (kept free of
//! the sandbox/resolver dependency); this module provides the one concrete
//! implementation, encoding the grant with the cross-platform
//! `sandbox-proto` wire type.

use std::os::unix::net::UnixStream;
use std::sync::Mutex;

use ah_sudo_broker::EgressGrantSink;
use sandbox_proto::ResolverControlMessage;

/// The production grant sink: writes an `AddHost` control line to the resolver
/// control channel (the broker's end of the `socketpair`).
pub struct ControlSocketGrantSink {
    control: Mutex<UnixStream>,
}

impl ControlSocketGrantSink {
    /// Wrap the broker's end of the resolver control channel.
    pub fn new(control: UnixStream) -> Self {
        Self {
            control: Mutex::new(control),
        }
    }
}

impl EgressGrantSink for ControlSocketGrantSink {
    fn grant(&self, host: &str) -> std::io::Result<()> {
        use std::io::Write;
        let line = ResolverControlMessage::AddHost {
            host: host.to_string(),
        }
        .encode();
        let mut guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        guard.write_all(line.as_bytes())?;
        guard.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The production sink writes exactly the resolver's `AddHost` control line.
    #[test]
    fn control_socket_sink_writes_add_host_line() {
        use std::io::Read;
        let (broker_end, mut resolver_end) = UnixStream::pair().unwrap();
        let sink = ControlSocketGrantSink::new(broker_end);
        sink.grant("granted.test").unwrap();
        let mut buf = [0u8; 64];
        resolver_end.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let n = resolver_end.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"add-host granted.test\n");
    }
}
