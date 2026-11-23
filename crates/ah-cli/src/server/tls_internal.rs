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
        self.execute_with(discover_local_names)
    }

    /// [`Self::execute`] with the discovery of the machine's own names
    /// supplied by the caller, so a test can present the same machine at two
    /// boots without touching its real interfaces.
    fn execute_with(&self, discover: impl FnOnce() -> Vec<String>) -> Result<InternalTlsReport> {
        let mut sans: BTreeSet<String> = self.sans.iter().cloned().collect();
        if self.discover_sans {
            sans.extend(discover());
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

/// One line of `/proc/net/if_inet6`: an IPv6 address of this machine and the
/// kernel's `IFA_F_*` flags for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ipv6Entry {
    address: std::net::Ipv6Addr,
    flags: u32,
}

/// `IFA_F_*` bits of `include/uapi/linux/if_addr.h` that make an address
/// unfit for a certificate: it is not the one clients will keep reaching the
/// machine on, or it is not usable at all.
///
/// - `IFA_F_TEMPORARY` (0x01): an RFC 4941 privacy address; it is replaced on
///   every boot and every `temp_valid_lft`.
/// - `IFA_F_OPTIMISTIC` (0x04) and `IFA_F_TENTATIVE` (0x40): duplicate address
///   detection has not finished.
/// - `IFA_F_DADFAILED` (0x08): another host has the address.
/// - `IFA_F_DEPRECATED` (0x20): its preferred lifetime ran out; no new
///   connections should use it.
///
/// `IFA_F_MANAGETEMPADDR` (0x100) is deliberately not here: it marks the
/// stable address that spawns the temporary ones.
const UNFIT_IPV6_FLAGS: u32 = 0x01 | 0x04 | 0x08 | 0x20 | 0x40;

/// Parse `/proc/net/if_inet6` (proc_net(5)): per line a 32 hex digit address,
/// then the interface index, prefix length, scope and flags (each hex) and
/// the interface name. A line that does not parse is skipped.
///
/// Only Linux has the file, so `discover_local_names` only calls this there.
/// The parser is pure and its tests are worth running on every platform, so it
/// is compiled for them too — without this gate a macOS build sees a function
/// with no caller outside `cfg(test)` and `-D warnings` makes that an error.
#[cfg(any(target_os = "linux", test))]
fn parse_if_inet6(text: &str) -> Vec<Ipv6Entry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let hex = fields.next().filter(|hex| hex.len() == 32)?;
            let address = std::net::Ipv6Addr::from(u128::from_str_radix(hex, 16).ok()?);
            // index, prefix length, scope, then the flags.
            let flags = u32::from_str_radix(fields.nth(3)?, 16).ok()?;
            Some(Ipv6Entry { address, flags })
        })
        .collect()
}

/// Whether an IPv6 address of this machine belongs in the server certificate:
/// a routable one that is not temporary, deprecated or still in duplicate
/// address detection (see [`UNFIT_IPV6_FLAGS`]). A unique-local address
/// (fc00::/7) stays: over a VPC or a tailnet it can be the address clients use.
fn is_stable_global_v6(entry: &Ipv6Entry) -> bool {
    let ip = entry.address;
    entry.flags & UNFIT_IPV6_FLAGS == 0
        && !(ip.is_loopback() || ip.is_unspecified() || ip.is_unicast_link_local())
}

/// The names a certificate should cover, from the machine's host name and its
/// addresses already read: pure, so the choice is testable on literal input.
fn discover_names_from(
    host: Option<String>,
    v4: &[std::net::Ipv4Addr],
    v6: &[Ipv6Entry],
) -> Vec<String> {
    let mut names = Vec::new();
    names.extend(host.filter(|host| !host.is_empty() && host != "localhost"));
    names.extend(
        v4.iter()
            .filter(|ip| !(ip.is_loopback() || ip.is_unspecified() || ip.is_link_local()))
            .map(|ip| ip.to_string()),
    );
    names.extend(
        v6.iter()
            .filter(|entry| is_stable_global_v6(entry))
            .map(|entry| entry.address.to_string()),
    );
    names
}

/// This machine's host name and the addresses of its interfaces a client could
/// reach it on: no loopback, no link-local, no unspecified, and on Linux no
/// temporary, deprecated or tentative IPv6 address.
///
/// `getifaddrs` carries no `IFA_F_*` flags, so the IPv6 addresses come from
/// `/proc/net/if_inet6` on Linux. Elsewhere (and if that file cannot be read)
/// every IPv6 address `getifaddrs` returns counts as stable: the appliance is
/// Linux only, and the flags are not available there.
fn discover_local_names() -> Vec<String> {
    let host = gethostname::gethostname().into_string().ok();
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    #[cfg(unix)]
    if let Ok(interfaces) = nix::ifaddrs::getifaddrs() {
        for interface in interfaces {
            let Some(address) = interface.address else {
                continue;
            };
            if let Some(a) = address.as_sockaddr_in() {
                v4.push(a.ip());
            } else if let Some(a) = address.as_sockaddr_in6() {
                v6.push(Ipv6Entry {
                    address: a.ip(),
                    flags: 0,
                });
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(text) = std::fs::read_to_string("/proc/net/if_inet6") {
        v6 = parse_if_inet6(&text);
    }
    discover_names_from(host, &v4, &v6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn is_link_local(ip: &std::net::IpAddr) -> bool {
        match ip {
            std::net::IpAddr::V4(v4) => v4.is_link_local(),
            // fe80::/10 (`Ipv6Addr::is_unicast_link_local` is stable).
            std::net::IpAddr::V6(v6) => v6.is_unicast_link_local(),
        }
    }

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

    /// A real `/proc/net/if_inet6` of a host behind IPv6 privacy extensions:
    /// loopback, a link-local, the stable global address (`PERMANENT`, with
    /// `MANAGETEMPADDR` that spawns temporaries), a live temporary one, a
    /// deprecated temporary one from an earlier lease, and an address in
    /// duplicate address detection.
    const IF_INET6: &str = "\
00000000000000000000000000000001 01 80 10 80       lo
fe80000000000000021122fffe334455 02 40 20 80     eth0
20010db8000000000000021122fffe33 02 40 00 180    eth0
20010db800000000a1b2c3d4e5f60718 02 40 00 01     eth0
20010db80000000000deadbeef000001 02 40 00 21     eth0
20010db800000000000000000000dad0 02 40 00 40     eth0
";

    fn v6(text: &str) -> Vec<String> {
        let entries = parse_if_inet6(text);
        discover_names_from(None, &[], &entries)
    }

    #[test]
    fn if_inet6_lines_parse_into_address_and_flags() {
        let entries = parse_if_inet6(IF_INET6);
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].address, std::net::Ipv6Addr::LOCALHOST);
        assert_eq!(entries[0].flags, 0x80);
        assert_eq!(entries[2].address.to_string(), "2001:db8::211:22ff:fe33");
        assert_eq!(entries[2].flags, 0x180);
        assert_eq!(entries[3].flags, 0x01);
        assert_eq!(entries[4].flags, 0x21);
        assert_eq!(entries[5].flags, 0x40);
    }

    #[test]
    fn malformed_if_inet6_lines_are_skipped_not_fatal() {
        let text = "garbage\n\n2001 02 40 00 00 eth0\nzz010db8000000000000000000000001 02 40 00 00 eth0\n20010db8000000000000000000000001 02 40 00 xx eth0\n20010db8000000000000000000000001 02 40 00 00 eth0\n";
        let entries = parse_if_inet6(text);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].address.to_string(), "2001:db8::1");
    }

    #[test]
    fn only_the_stable_global_ipv6_address_is_discovered() {
        // Temporary (0x01), deprecated temporary (0x21) and tentative (0x40)
        // addresses, loopback and link-local are out; the permanent address
        // that manages temporaries (0x180) stays.
        assert_eq!(v6(IF_INET6), vec!["2001:db8::211:22ff:fe33".to_string()]);
    }

    #[test]
    fn each_unfit_flag_alone_excludes_an_address() {
        for (flag, name) in [
            (0x01, "temporary"),
            (0x04, "optimistic"),
            (0x08, "dadfailed"),
            (0x20, "deprecated"),
            (0x40, "tentative"),
        ] {
            let text = format!("20010db8000000000000000000000001 02 40 00 {flag:02x} eth0\n");
            assert!(v6(&text).is_empty(), "{name} address was kept");
        }
        for flag in [0x00, 0x80, 0x100, 0x180, 0x200, 0x800] {
            let text = format!("20010db8000000000000000000000001 02 40 00 {flag:02x} eth0\n");
            assert_eq!(v6(&text).len(), 1, "flags {flag:#x} were refused");
        }
    }

    #[test]
    fn a_unique_local_address_is_kept() {
        let text = "fd000000000000000000000000000001 02 40 00 80 eth0\n";
        assert_eq!(v6(text), vec!["fd00::1".to_string()]);
    }

    #[test]
    fn host_name_and_ipv4_addresses_are_discovered_as_before() {
        let v4 = [
            std::net::Ipv4Addr::new(127, 0, 0, 1),
            std::net::Ipv4Addr::UNSPECIFIED,
            std::net::Ipv4Addr::new(169, 254, 169, 254),
            std::net::Ipv4Addr::new(10, 0, 0, 7),
        ];
        let names = discover_names_from(Some("ah-hub".to_string()), &v4, &[]);
        assert_eq!(names, vec!["ah-hub".to_string(), "10.0.0.7".to_string()]);
        assert!(discover_names_from(Some("localhost".to_string()), &[], &[]).is_empty());
        assert!(discover_names_from(Some(String::new()), &[], &[]).is_empty());
    }

    /// The reported defect: two boots of the same machine that differ only by
    /// the temporary IPv6 address (and a deprecated one left from the earlier
    /// boot's lease) must not reissue the server certificate.
    #[test]
    fn a_new_temporary_address_does_not_reissue_the_server_certificate() {
        let tmp = tempfile::tempdir().unwrap();
        let mut args = args(tmp.path(), &["192.0.2.10"]);
        args.discover_sans = true;
        let boot = |temporary: &str, deprecated: Option<&str>| {
            let mut text = String::from("20010db8000000000000021122fffe33 02 40 00 180 eth0\n");
            text.push_str(&format!("{temporary} 02 40 00 01 eth0\n"));
            if let Some(old) = deprecated {
                text.push_str(&format!("{old} 02 40 00 21 eth0\n"));
            }
            let names = discover_names_from(
                Some("ah-hub".to_string()),
                &[std::net::Ipv4Addr::new(10, 0, 0, 7)],
                &parse_if_inet6(&text),
            );
            move || names
        };
        let first = args.execute_with(boot("20010db800000000a1b2c3d4e5f60718", None)).unwrap();
        assert!(first.server_issued);
        let second = args
            .execute_with(boot(
                "20010db8000000001122334455667788",
                Some("20010db800000000a1b2c3d4e5f60718"),
            ))
            .unwrap();
        assert!(
            !second.server_issued,
            "reissued for SANs {:?} after {:?}",
            second.sans, first.sans
        );
        assert_eq!(first.sans, second.sans);
        assert!(first.sans.contains(&"2001:db8::211:22ff:fe33".to_string()));
        assert!(!first.sans.iter().any(|san| san.contains("a1b2")));
    }
}
