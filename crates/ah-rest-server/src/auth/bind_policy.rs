// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one rule every REST listener applies before it binds, and again to the
//! address it really bound (`server`): without a credential, it is served on a
//! loopback address only.
//!
//! An unauthenticated server resolves every caller to the tenant-zero owner
//! (`middleware::tenant`), so the address is the whole boundary. Every such
//! listener calls [`refuse_unauthenticated_non_loopback`], so they cannot drift
//! apart: the REST listener of the daemon (`ah daemon serve`, `ah server start`)
//! and of the standalone `ah-rest-server` binary, and the mock server's
//! (`bin/mock_server.rs`), for which nothing counts as a credential. What does
//! is the caller's: the daemon resolves its own, the standalone binary's are in
//! `auth::listener_auth`. The ACP gateway's rule is stricter: it listens only
//! with a login, on loopback too (`acp::gateway`). The metrics listener of
//! `ah server start` (`--metrics-listen`) serves no API and carries no
//! credential; the operator places it.
//!
//! This file uses the standard library only, so its rule and its tests build
//! on their own, without the rest of the crate.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

/// Whether `host` is a loopback address a listener may serve without a
/// credential: `127.0.0.0/8` or `::1`.
///
/// The unspecified addresses (`0.0.0.0`, `::`) listen on every interface, so
/// they are not loopback. Neither is an IPv4-mapped IPv6 address
/// (`::ffff:127.0.0.1`): it is spelled out here rather than left to
/// [`IpAddr::is_loopback`], so the rule does not change with how the standard
/// library treats mapped addresses.
pub fn is_loopback_bind(host: IpAddr) -> bool {
    match host {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6 == Ipv6Addr::LOCALHOST,
    }
}

/// A listener that would serve without a credential on an address other than
/// loopback. Its message names the listener, the address and what to do
/// instead; it never contains a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnauthenticatedNonLoopbackBind {
    /// The listener, as the message names it (`daemon REST`).
    pub server: &'static str,
    /// The address it was asked to bind.
    pub host: IpAddr,
    /// What the operator does instead: what to set to authenticate it, and
    /// where to bind it on loopback (`set AH_API_KEY …, or bind REST to
    /// 127.0.0.1/::1`).
    pub remedy: &'static str,
}

impl fmt::Display for UnauthenticatedNonLoopbackBind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "refusing to bind unauthenticated {} to non-loopback host {}; {}",
            self.server, self.host, self.remedy
        )
    }
}

impl std::error::Error for UnauthenticatedNonLoopbackBind {}

/// Refuse to serve `server` on `host` without a credential unless `host` is a
/// loopback address ([`is_loopback_bind`]). `auth_configured` is whether the
/// listener makes every request authenticate, as its own authentication
/// decides it (an API key, named keys, a bootstrap state or a JWT secret, from
/// whichever source the caller resolved them; `auth::listener_auth` for the
/// standalone server's listeners).
///
/// # Errors
///
/// [`UnauthenticatedNonLoopbackBind`] when `auth_configured` is false and
/// `host` is not loopback.
pub fn refuse_unauthenticated_non_loopback(
    server: &'static str,
    host: IpAddr,
    auth_configured: bool,
    remedy: &'static str,
) -> Result<(), UnauthenticatedNonLoopbackBind> {
    if auth_configured || is_loopback_bind(host) {
        return Ok(());
    }
    Err(UnauthenticatedNonLoopbackBind {
        server,
        host,
        remedy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    const REMEDY: &str = "set AH_API_KEY, or bind it to 127.0.0.1/::1";

    fn refused(host: IpAddr, auth: bool) -> bool {
        refuse_unauthenticated_non_loopback("test REST", host, auth, REMEDY).is_err()
    }

    /// Loopback is served without a credential: every `127.0.0.0/8` address
    /// and `::1`.
    #[test]
    fn loopback_binds_need_no_credential() {
        for host in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
            IpAddr::V4(Ipv4Addr::new(127, 255, 255, 254)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ] {
            assert!(!refused(host, false), "{host}");
        }
    }

    /// Without a credential every other address is refused: a routable one,
    /// both unspecified addresses and an IPv4-mapped loopback.
    #[test]
    fn non_loopback_binds_without_a_credential_are_refused() {
        for host in [
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
            IpAddr::V6(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped()),
        ] {
            assert!(
                refused(host, false),
                "{host} was served without a credential"
            );
            // Negative control: with a credential the same address is served.
            assert!(!refused(host, true), "{host} was refused with a credential");
        }
    }

    /// The message names the listener, the address and what to set, so an
    /// operator can act on it without reading the code.
    #[test]
    fn the_refusal_names_the_listener_the_address_and_the_remedy() {
        let error = refuse_unauthenticated_non_loopback(
            "daemon REST",
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            false,
            "set AH_API_KEY or AH_JWT_SECRET, or bind REST to 127.0.0.1/::1",
        )
        .expect_err("refused");
        assert_eq!(
            error.to_string(),
            "refusing to bind unauthenticated daemon REST to non-loopback host 0.0.0.0; set \
             AH_API_KEY or AH_JWT_SECRET, or bind REST to 127.0.0.1/::1"
        );
    }
}
