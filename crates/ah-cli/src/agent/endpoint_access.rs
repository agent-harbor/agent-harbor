// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a sandboxed session reaches its authenticated endpoints (Sensitive
//! Data Sources SDS10; `specs/Sensitive-Data-Sources.md` § "Authenticated
//! endpoints as implemented (SDS10)").
//!
//! The daemon starts a broker per granted endpoint on the host's loopback
//! interface and gives the launch its secret-free URL in
//! `AH_ENDPOINT_<NAME>_URL`. The sandbox reaches the host's loopback only
//! through its slirp uplink, and only for the ports a launch names: so each
//! broker's port becomes a per-port exception, and the URL's host is
//! rewritten to the slirp host address, exactly as for the daemon's session
//! listener (`AH_DAEMON_SESSION_URL`). The URL never carries a secret; the
//! session authenticates to the broker with its own capability token.
//!
//! Only a loopback URL with a port and a scheme a broker serves
//! (`postgres`, `postgresql`, `http`, `tcp`) is carried. Without an uplink
//! the sandbox cannot reach the host at all, so no URL is passed (the
//! endpoint is unavailable to that session, and the launch says so).

use std::net::Ipv4Addr;

/// Whether `key` names an endpoint URL (`AH_ENDPOINT_<NAME>_URL`).
pub fn is_endpoint_url_variable(key: &str) -> bool {
    ah_config_types::data_sources::endpoints::is_endpoint_url_env(key)
}

/// The endpoint access a sandboxed session gets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxEndpointAccess {
    /// `AH_ENDPOINT_<NAME>_URL` entries, rewritten to `host`.
    pub env: Vec<(String, String)>,
    /// The brokers' host ports, to name as per-port exceptions.
    pub host_loopback_ports: Vec<u16>,
    /// The variables that could not be carried, and why.
    pub dropped: Vec<(String, &'static str)>,
}

/// Carry the endpoint URLs among `launcher_env` into a sandbox whose host
/// loopback is `host` through its uplink (`None`: no uplink).
pub fn sandbox_endpoint_access(
    launcher_env: impl IntoIterator<Item = (String, String)>,
    host: Option<Ipv4Addr>,
) -> SandboxEndpointAccess {
    let mut access = SandboxEndpointAccess::default();
    for (key, value) in launcher_env {
        if !is_endpoint_url_variable(&key) {
            continue;
        }
        let Some(host) = host else {
            access.dropped.push((key, "the sandbox has no network uplink"));
            continue;
        };
        let Ok(mut url) = url::Url::parse(value.trim()) else {
            access.dropped.push((key, "not a URL"));
            continue;
        };
        if !matches!(url.scheme(), "postgres" | "postgresql" | "http" | "tcp") {
            access.dropped.push((key, "not a broker URL"));
            continue;
        }
        if !url.username().is_empty() || url.password().is_some() {
            // A broker URL never carries credentials; one that does was not
            // made by the daemon.
            access.dropped.push((key, "the URL carries credentials"));
            continue;
        }
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            // A URL of a non-special scheme (`postgres:`, `tcp:`) keeps its host
            // as text, an IP address included.
            Some(url::Host::Domain(domain)) => {
                ah_config_types::data_sources::endpoints::is_loopback_host(domain)
            }
            None => false,
        };
        let Some(port) = url.port() else {
            access.dropped.push((key, "the URL has no port"));
            continue;
        };
        if !loopback || url.set_host(Some(&host.to_string())).is_err() {
            access.dropped.push((key, "not a loopback broker URL"));
            continue;
        }
        if !access.host_loopback_ports.contains(&port) {
            access.host_loopback_ports.push(port);
        }
        access.env.push((key, url.to_string()));
    }
    access
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLIRP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn endpoint_urls_are_rewritten_to_the_uplink_and_their_ports_named() {
        let access = sandbox_endpoint_access(
            env(&[
                (
                    "AH_ENDPOINT_ANALYTICS_DB_URL",
                    "postgres://127.0.0.1:41733/analytics",
                ),
                ("AH_ENDPOINT_API_URL", "http://127.0.0.1:41800"),
                ("AH_ENDPOINT_MQ_URL", "tcp://localhost:41900"),
                ("AH_SESSION_TOKEN", "not-an-endpoint"),
                ("AH_ENDPOINT_URL", "postgres://127.0.0.1:1/x"),
            ]),
            Some(SLIRP),
        );
        assert_eq!(
            access.env,
            env(&[
                (
                    "AH_ENDPOINT_ANALYTICS_DB_URL",
                    "postgres://10.0.2.2:41733/analytics"
                ),
                ("AH_ENDPOINT_API_URL", "http://10.0.2.2:41800/"),
                ("AH_ENDPOINT_MQ_URL", "tcp://10.0.2.2:41900"),
            ])
        );
        assert_eq!(access.host_loopback_ports, vec![41733, 41800, 41900]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_secret_free_loopback_broker_urls_cross() {
        let access = sandbox_endpoint_access(
            env(&[
                (
                    "AH_ENDPOINT_A_URL",
                    "postgres://ro:hunter2@127.0.0.1:5432/x",
                ),
                ("AH_ENDPOINT_B_URL", "postgres://db.example.test:5432/x"),
                ("AH_ENDPOINT_C_URL", "https://127.0.0.1:443/"),
                ("AH_ENDPOINT_D_URL", "postgres://127.0.0.1/x"),
                ("AH_ENDPOINT_E_URL", "not a url"),
            ]),
            Some(SLIRP),
        );
        assert!(access.env.is_empty(), "{access:?}");
        assert!(access.host_loopback_ports.is_empty());
        assert_eq!(access.dropped.len(), 5);
        let without_uplink = sandbox_endpoint_access(
            env(&[("AH_ENDPOINT_A_URL", "postgres://127.0.0.1:41733/x")]),
            None,
        );
        assert!(without_uplink.env.is_empty());
        assert_eq!(
            without_uplink.dropped[0].1,
            "the sandbox has no network uplink"
        );
    }
}
