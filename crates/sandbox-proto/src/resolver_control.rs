// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resolver control-channel wire format (EG0).
//!
//! A control message sent by the trusted egress broker to the in-netns
//! filtering resolver (`sandbox-core`'s `dns_filter`) over a
//! capability-authenticated control fd. The wire form is a single
//! newline-terminated text line (`add-host <fqdn>`), deliberately
//! dependency-free and trivially auditable.
//!
//! This is the **single source of truth** for the grant line: the Linux-only
//! resolver in `sandbox-core` re-exports it and decodes incoming lines, while
//! the cross-platform egress broker (`ah-egress-broker`) encodes and writes
//! them. It lives here (not in the Linux-only `sandbox-core`) so the broker and
//! its consumers build on every platform.

/// A control message sent by the trusted egress broker to the in-netns filtering
/// resolver over the resolver control channel (EG0).
///
/// The wire form is a single newline-terminated text line (`add-host <fqdn>`),
/// deliberately dependency-free and trivially auditable — the channel is a
/// capability-authenticated fd, so a compact text protocol is sufficient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolverControlMessage {
    /// Admit `host` to the running allowlist (widen egress). The resolver's next
    /// lookup of `host` then forwards upstream and populates the nft set, so the
    /// guest's retried connection succeeds.
    AddHost {
        /// The fully-qualified hostname (or `*.suffix` / `*`) to admit.
        host: String,
    },
}

impl ResolverControlMessage {
    /// The control-line prefix for an [`AddHost`](Self::AddHost) message.
    const ADD_HOST_PREFIX: &'static str = "add-host ";

    /// Encode this message as a single newline-terminated control line.
    pub fn encode(&self) -> String {
        match self {
            ResolverControlMessage::AddHost { host } => {
                format!("{}{}\n", Self::ADD_HOST_PREFIX, host.trim())
            }
        }
    }

    /// Decode a single control line (without its trailing newline). Returns
    /// `None` for an empty or unrecognized line (fail-closed: an unknown control
    /// verb is ignored rather than mis-applied).
    pub fn decode(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        if let Some(host) = line.strip_prefix(Self::ADD_HOST_PREFIX) {
            let host = host.trim();
            if host.is_empty() {
                return None;
            }
            return Some(ResolverControlMessage::AddHost {
                host: host.to_string(),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_host_round_trips() {
        let msg = ResolverControlMessage::AddHost {
            host: "api.example.com".to_string(),
        };
        assert_eq!(msg.encode(), "add-host api.example.com\n");
        assert_eq!(
            ResolverControlMessage::decode("add-host api.example.com"),
            Some(msg)
        );
    }

    #[test]
    fn decode_rejects_empty_and_unknown() {
        assert_eq!(ResolverControlMessage::decode(""), None);
        assert_eq!(ResolverControlMessage::decode("   "), None);
        assert_eq!(ResolverControlMessage::decode("add-host "), None);
        assert_eq!(ResolverControlMessage::decode("drop-host x.test"), None);
    }
}
