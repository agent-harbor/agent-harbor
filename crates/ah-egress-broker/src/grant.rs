// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grant application: the egress analog of the sudo broker's
//! `session_store.record` + `sudo -v`.
//!
//! When a domain request is approved, the broker must actually **open egress**
//! to the host. It does so by sending an
//! [`AddHost`](sandbox_core::process::dns_filter::ResolverControlMessage::AddHost)
//! control message to the in-netns filtering resolver, which widens its running
//! allowlist so the guest's next lookup of the host forwards upstream and
//! populates the nftables dynamic set — the connection then succeeds.
//!
//! The channel to the resolver is a **capability**: it is an inherited fd (one
//! end of a `socketpair` created by the trusted launcher) that the guest never
//! holds, so only the broker/supervisor can apply a grant. This is why no
//! peer-cred check is needed on the resolver side — reachability *is* the
//! authorization, and the guest cannot reach it.

use std::os::unix::net::UnixStream;
use std::sync::Mutex;

use sandbox_core::process::dns_filter::ResolverControlMessage;

/// The seam the broker applies an approved grant through. Kept as a trait so the
/// production control-socket writer, a test-recording sink, and (later) a REST/
/// supervisor bridge are all interchangeable — the broker only ever holds a
/// `dyn EgressGrantSink`.
///
/// Fail-closed contract: a sink that cannot apply the grant returns `Err`; the
/// broker then denies the request rather than telling the agent egress is open
/// when it is not.
pub trait EgressGrantSink: Send + Sync {
    /// Open egress to `host` (already normalized). Returns `Err` if the grant
    /// could not be applied.
    fn grant(&self, host: &str) -> std::io::Result<()>;
}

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

/// A grant sink that records every granted host, for tests and for the focused
/// broker/approval-bus proof (request → pending → resolve → `AddHost` sent).
#[derive(Default)]
pub struct RecordingGrantSink {
    granted: Mutex<Vec<String>>,
    /// When `true`, `grant` returns an error (to exercise the broker's
    /// fail-closed path when grant application fails).
    fail: bool,
}

impl RecordingGrantSink {
    /// A sink that records grants and always succeeds.
    pub fn new() -> Self {
        Self::default()
    }

    /// A sink whose `grant` always fails (to prove the broker denies when the
    /// grant cannot be applied).
    pub fn failing() -> Self {
        Self {
            granted: Mutex::new(Vec::new()),
            fail: true,
        }
    }

    /// Snapshot of the hosts granted so far, in order.
    pub fn granted(&self) -> Vec<String> {
        self.granted.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl EgressGrantSink for RecordingGrantSink {
    fn grant(&self, host: &str) -> std::io::Result<()> {
        if self.fail {
            return Err(std::io::Error::other("grant sink configured to fail"));
        }
        self.granted.lock().unwrap_or_else(|e| e.into_inner()).push(host.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_sink_captures_grants() {
        let sink = RecordingGrantSink::new();
        sink.grant("api.example.com").unwrap();
        sink.grant("cdn.example.net").unwrap();
        assert_eq!(sink.granted(), vec!["api.example.com", "cdn.example.net"]);
    }

    #[test]
    fn failing_sink_errs() {
        let sink = RecordingGrantSink::failing();
        assert!(sink.grant("x.test").is_err());
        assert!(sink.granted().is_empty());
    }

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
