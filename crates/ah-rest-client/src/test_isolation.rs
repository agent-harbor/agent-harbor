// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test run reaches only servers on this host
//! (`specs/Self-Hosted-Fleet.md` §"Under a test run").
//!
//! Under a test run (`ah_domain_types::test_harness::under_test_run_with`:
//! `NEXTEST`, `AH_TEST_HARNESS` or `AH_TEST_SUITE_RUN_ID`) every server a test
//! uses is a stand-in on loopback. On 2026-12-03 test daemons that had lost
//! the suite's isolation of the host's managed configuration signed in to the
//! production hub with the host's API key and asked it to enroll the host's
//! device
//! (`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).
//! This is the one check every client of a server shares: the fleet's
//! declarations and reconcile loop, the CLI's server resolution, and every
//! request [`crate::RestClient`] sends. Whatever a test's environment or
//! configuration says, it neither signs in to nor talks to a server that is
//! not on this host, and says so loudly.

use std::ffi::OsString;
use std::net::{IpAddr, ToSocketAddrs};

/// Why `server` (a URL) is refused under a test run, or `None` when it may be
/// used: not a test run, or every address the URL's host has is a loopback
/// address.
///
/// A host name is resolved, so the stand-in names a test maps to loopback
/// (`localhost`, its sandbox's hosts file) still work; a name that does not
/// resolve is refused, since nothing shows it is on this host. Only a test run
/// pays for the lookup.
pub fn off_host_refusal(server: &str) -> Option<String> {
    off_host_refusal_with(server, |name| std::env::var_os(name), resolve)
}

/// [`off_host_refusal`] with the environment and the resolver injected.
pub fn off_host_refusal_with(
    server: &str,
    env: impl Fn(&str) -> Option<OsString>,
    resolve: impl Fn(&str, u16) -> std::io::Result<Vec<IpAddr>>,
) -> Option<String> {
    if !ah_domain_types::test_harness::under_test_run_with(env) {
        return None;
    }
    let refuse = |why: String| {
        Some(format!(
            "refused under a test run: {server} {why}; a test may reach only servers on this host"
        ))
    };
    let url = match url::Url::parse(server) {
        Ok(url) => url,
        Err(error) => return refuse(format!("is not a URL ({error})")),
    };
    let Some(host) = url.host() else {
        return refuse("has no host".to_string());
    };
    let addresses = match host {
        url::Host::Ipv4(ip) => vec![IpAddr::V4(ip)],
        url::Host::Ipv6(ip) => vec![IpAddr::V6(ip)],
        url::Host::Domain(name) => {
            let port = url.port_or_known_default().unwrap_or(80);
            match resolve(name, port) {
                Ok(addresses) if !addresses.is_empty() => addresses,
                Ok(_) => return refuse("resolves to no address".to_string()),
                Err(error) => return refuse(format!("does not resolve ({error})")),
            }
        }
    };
    match addresses.iter().find(|address| !address.is_loopback()) {
        Some(outside) => refuse(format!("is not on this host ({outside})")),
        None => None,
    }
}

fn resolve(name: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
    Ok((name, port).to_socket_addrs()?.map(|address| address.ip()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_run(name: &str) -> Option<OsString> {
        (name == "NEXTEST").then(|| OsString::from("1"))
    }

    fn production(_: &str) -> Option<OsString> {
        None
    }

    fn resolver(
        answer: &'static [&'static str],
    ) -> impl Fn(&str, u16) -> std::io::Result<Vec<IpAddr>> {
        move |_, _| Ok(answer.iter().map(|ip| ip.parse().unwrap()).collect())
    }

    fn unresolvable(_: &str, _: u16) -> std::io::Result<Vec<IpAddr>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such host",
        ))
    }

    /// The server of the 2026-12-03 leak (a mesh address) and a LAN name are
    /// refused under a test run, naming the server and the address.
    #[test]
    fn a_server_off_this_host_is_refused_under_a_test_run() {
        let refusal = off_host_refusal_with("http://100.83.29.229:39030", test_run, unresolvable)
            .expect("refused");
        assert!(refusal.contains("http://100.83.29.229:39030"), "{refusal}");
        assert!(refusal.contains("not on this host"), "{refusal}");
        assert!(
            off_host_refusal_with(
                "http://hub.example:39030",
                test_run,
                resolver(&["10.100.0.19"])
            )
            .is_some()
        );
        // One loopback address among others does not make a host local.
        assert!(
            off_host_refusal_with(
                "http://hub.example",
                test_run,
                resolver(&["127.0.0.1", "10.100.0.19"])
            )
            .is_some()
        );
    }

    /// Stand-ins on loopback, by address or by a name a test maps there,
    /// are allowed.
    #[test]
    fn a_loopback_server_is_allowed_under_a_test_run() {
        for server in [
            "http://127.0.0.1:39030",
            "http://[::1]:8080/api",
            "https://127.0.0.5",
        ] {
            assert_eq!(
                off_host_refusal_with(server, test_run, unresolvable),
                None,
                "{server}"
            );
        }
        assert_eq!(
            off_host_refusal_with(
                "http://hub.test:4000",
                test_run,
                resolver(&["127.0.0.1", "::1"])
            ),
            None
        );
    }

    /// A name that does not resolve, and a value that is not a URL, are
    /// refused: nothing shows they are on this host.
    #[test]
    fn an_unresolvable_or_malformed_server_is_refused_under_a_test_run() {
        assert!(off_host_refusal_with("http://nowhere.invalid", test_run, unresolvable).is_some());
        assert!(off_host_refusal_with("not a url", test_run, unresolvable).is_some());
    }

    /// A name that resolves to no address at all is refused too: nothing
    /// shows it is on this host.
    #[test]
    fn a_name_that_resolves_to_no_address_is_refused_under_a_test_run() {
        let refusal = off_host_refusal_with("http://hub.example:39030", test_run, resolver(&[]))
            .expect("refused");
        assert!(refusal.contains("http://hub.example:39030"), "{refusal}");
    }

    /// Outside a test run nothing is refused and nothing is resolved.
    #[test]
    fn production_is_never_refused() {
        let panicking = |_: &str, _: u16| -> std::io::Result<Vec<IpAddr>> {
            panic!("production must not resolve")
        };
        assert_eq!(
            off_host_refusal_with("http://100.83.29.229:39030", production, panicking),
            None
        );
        assert_eq!(
            off_host_refusal_with("http://hub.example", production, panicking),
            None
        );
    }
}
