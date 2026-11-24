// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server tls-internal`: create or renew the self-hosted hub's internal TLS
//! root CA and server certificate (`tls_mode = "internal-ca"`,
//! `specs/One-Click-Cloud-Launchers.md` § "Automatic TLS Provisioning",
//! `specs/CLI/server.md` § `ah server tls-internal`).
//!
//! The appliance runs it before its TLS terminator starts, on every boot and
//! from a timer, as the account that owns the state directory. It prints the
//! root's SHA-256 SPKI fingerprint (public information) and never a key. The
//! logic is [`ah_rest_server::tls_internal`]; this file is argument handling
//! and discovery of the machine's own addresses.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Args;

use ah_rest_server::bootstrap_token::{DEFAULT_STATE_DIR, STATE_DIR_ENV};
use ah_rest_server::tls_internal::{InternalTlsReport, ensure_internal_tls};

/// Arguments of `ah server tls-internal`.
#[derive(Args, Debug, Clone)]
pub struct TlsInternalArgs {
    /// The hub state directory (the persistent data volume); the certificates
    /// live in `<state-dir>/identity/tls-internal` unless `--dir` is given.
    #[arg(
        long,
        value_name = "PATH",
        env = STATE_DIR_ENV,
        default_value = DEFAULT_STATE_DIR
    )]
    pub state_dir: PathBuf,

    /// Override the directory holding the root CA and server certificate.
    #[arg(long, value_name = "PATH")]
    pub dir: Option<PathBuf>,

    /// An IP address or host name the server certificate must cover (the
    /// hub's public address, private address, tailnet name). Repeatable;
    /// comma-separated in `AH_TLS_SANS`.
    #[arg(
        long = "tls-san",
        value_name = "ADDRESS",
        env = "AH_TLS_SANS",
        value_delimiter = ','
    )]
    pub sans: Vec<String>,

    /// Also cover this machine's host name and the global addresses of its
    /// network interfaces. An address a cloud provider NATs to the machine
    /// (a public IPv4) is on no interface: pass it with `--tls-san`.
    #[arg(long)]
    pub discover_sans: bool,

    /// Print only the root's fingerprint (what the bootstrap token's `_fp_`
    /// suffix carries), for scripts.
    #[arg(long)]
    pub print_fingerprint: bool,
}

impl TlsInternalArgs {
    /// The directory the certificates live in.
    pub fn tls_dir(&self) -> PathBuf {
        self.dir.clone().unwrap_or_else(|| self.state_dir.join("identity/tls-internal"))
    }

    /// The command without its printing: usable, and testable, as a library call.
    pub fn execute(&self) -> Result<InternalTlsReport> {
        let mut sans: BTreeSet<String> = self.sans.iter().cloned().collect();
        if self.discover_sans {
            sans.extend(discover_local_names());
        }
        let sans: Vec<String> = sans.into_iter().collect();
        ensure_internal_tls(&self.tls_dir(), &sans).with_context(|| {
            format!(
                "prepare the internal TLS CA in {}",
                self.tls_dir().display()
            )
        })
    }

    /// Run the command and print its result.
    pub async fn run(self) -> Result<()> {
        let print_fingerprint = self.print_fingerprint;
        let report = tokio::task::spawn_blocking(move || self.execute())
            .await
            .context("join the tls-internal task")??;
        #[allow(clippy::disallowed_methods)]
        if print_fingerprint {
            println!("{}", report.root_fingerprint);
        } else {
            println!(
                "Internal TLS root CA SHA-256 SPKI fingerprint: {}",
                report.root_fingerprint
            );
            println!(
                "Server certificate for {}: {}",
                report.sans.join(", "),
                match (report.root_generated, report.server_issued) {
                    (true, _) => "issued (new root CA created)",
                    (false, true) => "issued",
                    (false, false) => "unchanged",
                }
            );
        }
        Ok(())
    }
}

/// This machine's host name and the addresses of its interfaces a client could
/// reach it on: no loopback, no link-local, no unspecified.
fn discover_local_names() -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(host) = gethostname::gethostname().into_string() {
        if !host.is_empty() && host != "localhost" {
            names.push(host);
        }
    }
    #[cfg(unix)]
    if let Ok(interfaces) = nix::ifaddrs::getifaddrs() {
        for interface in interfaces {
            let Some(address) = interface.address else {
                continue;
            };
            let ip: std::net::IpAddr = if let Some(v4) = address.as_sockaddr_in() {
                std::net::IpAddr::V4(v4.ip())
            } else if let Some(v6) = address.as_sockaddr_in6() {
                std::net::IpAddr::V6(v6.ip())
            } else {
                continue;
            };
            if !(ip.is_loopback() || ip.is_unspecified() || is_link_local(&ip)) {
                names.push(ip.to_string());
            }
        }
    }
    names
}

#[cfg(unix)]
fn is_link_local(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_link_local(),
        // fe80::/10 (`Ipv6Addr::is_unicast_link_local` is stable).
        std::net::IpAddr::V6(v6) => v6.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dir: &std::path::Path, sans: &[&str]) -> TlsInternalArgs {
        TlsInternalArgs {
            state_dir: dir.to_path_buf(),
            dir: None,
            sans: sans.iter().map(|s| s.to_string()).collect(),
            discover_sans: false,
            print_fingerprint: false,
        }
    }

    #[test]
    fn the_certificates_live_under_the_state_directorys_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let report = args(tmp.path(), &["192.0.2.10"]).execute().unwrap();
        assert!(tmp.path().join("identity/tls-internal/root-ca.crt").is_file());
        assert_eq!(report.sans, vec!["192.0.2.10".to_string()]);
    }

    #[test]
    fn without_any_address_the_command_refuses() {
        let tmp = tempfile::tempdir().unwrap();
        let error = args(tmp.path(), &[]).execute().unwrap_err();
        assert!(format!("{error:#}").contains("--tls-san"), "{error:#}");
    }

    #[cfg(unix)]
    #[test]
    fn discovery_never_offers_loopback_or_link_local_addresses() {
        for name in discover_local_names() {
            if let Ok(ip) = name.parse::<std::net::IpAddr>() {
                assert!(
                    !ip.is_loopback() && !ip.is_unspecified() && !is_link_local(&ip),
                    "{name}"
                );
            }
        }
    }
}
