// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private destinations a user lets sandboxes reach although
//! slirp4netns's host-reach policy refuses the host's LAN (SEC-464).
//!
//! **Interim, pending the owner's ruling (operator item 173).** The
//! host-reach policy (`super::slirp4netns_host_reach`) refuses the host's
//! LAN by default: every on-link prefix of the host's interfaces and the
//! private ranges. A workload that needs one service there (a model server
//! on the LAN, a proxy) is named here, as a CIDR block (every port) or as
//! `host:port` (that service alone), and the policy admits it. Whether the
//! default should stay deny, and where the list should live, is the owner's
//! decision; until then:
//!
//! - the user lists destinations in [`USER_FILE_NAME`] in their Agent Harbor
//!   configuration directory (`$XDG_CONFIG_HOME/agent-harbor`, default
//!   `~/.config/agent-harbor`), which every full sandbox seals read-only
//!   (`fs_policy::protect_agent_harbor_config`), so a workload cannot widen
//!   its next launch's reach; the launch reads it when it starts slirp4netns
//!   ([`from_user_config`]);
//! - a launcher adds its own with `ProcessManager::with_private_destinations`
//!   (`ah` is to add the configured LLM endpoint there: the fleet half, see
//!   `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7).
//!
//! No entry opens the host's loopback, an unspecified address, a link-local
//! address or a cloud metadata service: such an entry is refused when it is
//! read, and a name that resolves to one admits nothing there, since the
//! policy refuses those before it reads any admission.

use std::ffi::OsString;
use std::fmt;
use std::io::Read as _;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ah_domain_types::agent_harbor_state::{StatePlatform, agent_harbor_protected_config};
use tracing::{debug, warn};

use super::EgressNetwork;
use super::slirp4netns_host_reach::{self, AdmittedRange, Refusal};
use crate::Result;
use crate::error::Error;

/// The file, in the user's Agent Harbor configuration directory, that lists
/// the private destinations sandboxes may reach.
pub const USER_FILE_NAME: &str = "sandbox-private-destinations.toml";

/// The longest file accepted: a list of destinations is a few lines.
const USER_FILE_MAX_BYTES: u64 = 64 * 1024;

/// One destination a sandbox may reach although it is on the host's LAN or
/// in private space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateDestination {
    /// An address range, at every port: `10.20.0.0/16`, `192.168.1.7`,
    /// `fd12:3456::/48`.
    Range(EgressNetwork),
    /// One service, an address at one port: `192.168.1.7:11434`,
    /// `[fd12::7]:8443`.
    Service(SocketAddr),
    /// One service by host name, resolved when the launch starts:
    /// `llm.lan:11434`.
    NamedService {
        /// The host name (RFC 1123).
        name: String,
        /// The port, TCP and UDP alike.
        port: u16,
    },
}

impl fmt::Display for PrivateDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Range(range) => write!(f, "{range}"),
            Self::Service(service) => write!(f, "{service}"),
            Self::NamedService { name, port } => write!(f, "{name}:{port}"),
        }
    }
}

impl PrivateDestination {
    /// The private destination an LLM endpoint's base URL names, for a
    /// launcher to admit the endpoint its agent is pointed at:
    /// `http://192.168.1.50:11434/v1` is `192.168.1.50:11434`, and
    /// `https://llm.corp.example/v1` is `llm.corp.example:443`; with no port
    /// in the URL, the scheme's (80 for `http`, 443 for `https`).
    ///
    /// `None` for a URL that is not `http` or `https` with a host, and for an
    /// endpoint that needs no admission or may never have one: the host's
    /// loopback (`localhost` included) and slirp4netns's own addresses for
    /// it (the host alias, which the launch's named host loopback ports
    /// open, and the sandbox's DNS address), link-local addresses and the
    /// cloud metadata services. A public endpoint is returned as well:
    /// admitting it changes nothing, and its name may resolve into the LAN.
    pub fn from_endpoint_url(url: &str) -> Option<Self> {
        let (scheme, rest) = url.trim().split_once("://")?;
        let default_port = match scheme.to_ascii_lowercase().as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let authority = rest.split(['/', '?', '#']).next()?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        let (host, port) = split_host_port(host_port, default_port)?;
        let lowercase = host.to_ascii_lowercase();
        if lowercase == "localhost" || lowercase.ends_with(".localhost") {
            return None;
        }
        let spelled = match host.parse::<IpAddr>() {
            Ok(ip) if is_slirp_alias(ip) => return None,
            Ok(IpAddr::V6(v6)) => format!("[{v6}]:{port}"),
            _ => format!("{host}:{port}"),
        };
        spelled.parse().ok()
    }
}

/// The host and port of a URL's authority (`host`, `host:port`, `[v6]`,
/// `[v6]:port`), `default_port` when it names none.
fn split_host_port(authority: &str, default_port: u16) -> Option<(&str, u16)> {
    if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        return Some((host, port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host, port.parse().ok()?)),
        None => Some((authority, default_port)),
    }
}

/// Whether `ip` is one of slirp4netns's own addresses in the sandbox's
/// network: the host alias ([`super::SLIRP_HOST_ADDR`], which reaches the
/// host's loopback) or the DNS address.
fn is_slirp_alias(ip: IpAddr) -> bool {
    ip == IpAddr::V4(super::SLIRP_HOST_ADDR)
        || super::SLIRP_DNS_ADDR.parse::<IpAddr>().is_ok_and(|dns| dns == ip)
}

/// Why `ip` can never be a private destination, if it cannot.
fn never_admitted(ip: IpAddr) -> Option<&'static str> {
    match slirp4netns_host_reach::classify(ip)? {
        Refusal::Loopback => Some("the host's loopback (name its ports to the launcher instead)"),
        Refusal::Unspecified => Some("an unspecified address"),
        Refusal::LinkLocal => Some("a link-local address"),
        Refusal::Metadata => Some("a cloud metadata service"),
        _ => None,
    }
}

/// Whether `name` is a host name as RFC 1123 spells one: dot-separated
/// labels of letters, digits and hyphens, none starting or ending with a
/// hyphen, at most 63 characters each and 253 in all.
fn is_host_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl FromStr for PrivateDestination {
    type Err = Error;

    /// A CIDR block (`10.20.0.0/16`), an address (`192.168.1.7`, every
    /// port), an address at a port (`192.168.1.7:11434`, `[fd12::7]:8443`) or
    /// a host name at a port (`llm.lan:11434`).
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for anything else, for port 0, for a `/0` block
    /// (every LAN at once: list the ranges meant), and for the destinations
    /// no entry may open: the host's loopback, an unspecified address, a
    /// link-local address and the cloud metadata services.
    fn from_str(text: &str) -> Result<Self> {
        let text = text.trim();
        let invalid = |why: &str| Error::Config(format!("private destination {text:?}: {why}"));
        let refuse_address = |ip: IpAddr| match never_admitted(ip) {
            Some(what) => Err(invalid(&format!("{ip} is {what}, which no entry opens"))),
            None => Ok(()),
        };
        if text.is_empty() {
            return Err(invalid("empty"));
        }
        let destination = if let Some((addr, prefix)) = text.split_once('/') {
            let addr: IpAddr =
                addr.parse().map_err(|_| invalid("not an address before the prefix length"))?;
            let prefix: u8 =
                prefix.parse().map_err(|_| invalid("not a prefix length after the address"))?;
            if prefix == 0 {
                return Err(invalid(
                    "a /0 block admits every LAN; list the ranges meant",
                ));
            }
            let range = EgressNetwork::new(addr, prefix).map_err(|e| invalid(&e.to_string()))?;
            refuse_address(range.addr())?;
            Self::Range(range)
        } else if let Ok(ip) = text.parse::<IpAddr>() {
            refuse_address(ip)?;
            Self::Range(EgressNetwork::from(ip))
        } else if let Ok(service) = text.parse::<SocketAddr>() {
            if service.port() == 0 {
                return Err(invalid("port 0"));
            }
            refuse_address(service.ip())?;
            Self::Service(service)
        } else if let Some((name, port)) = text.rsplit_once(':') {
            let port: u16 = port
                .parse()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| invalid("not a port (1-65535) after the host name"))?;
            if !is_host_name(name) {
                return Err(invalid("not a host name before the port"));
            }
            Self::NamedService {
                name: name.to_ascii_lowercase(),
                port,
            }
        } else {
            return Err(invalid(
                "not a CIDR block, an address, an address:port or a host:port",
            ));
        };
        Ok(destination)
    }
}

/// The admissions `destinations` give slirp4netns's host-reach policy: a
/// range whole, a service at its port; a host name is resolved now
/// (`getaddrinfo(3)`), each of its addresses at its port. A name that does
/// not resolve admits nothing (and is logged): the destination stays
/// refused, never the launch.
pub(crate) fn admissions<'a>(
    destinations: impl IntoIterator<Item = &'a PrivateDestination>,
) -> Vec<AdmittedRange> {
    let mut admitted = Vec::new();
    for destination in destinations {
        match destination {
            PrivateDestination::Range(range) => {
                admitted.push(AdmittedRange::new(range.addr(), range.prefix_len()));
            }
            PrivateDestination::Service(service) => {
                admitted.push(AdmittedRange::at_port(service.ip(), service.port()));
            }
            PrivateDestination::NamedService { name, port } => {
                match (name.as_str(), *port).to_socket_addrs() {
                    Ok(addresses) => {
                        for address in addresses {
                            if let Some(what) = never_admitted(address.ip()) {
                                warn!(
                                    destination = %destination,
                                    address = %address.ip(),
                                    "a private destination resolves to {what}, which no entry \
                                     opens; that address stays refused"
                                );
                                continue;
                            }
                            debug!(destination = %destination, address = %address, "private destination resolved");
                            admitted.push(AdmittedRange::at_port(address.ip(), *port));
                        }
                    }
                    Err(e) => warn!(
                        destination = %destination,
                        error = %e,
                        "a private destination does not resolve; it stays refused"
                    ),
                }
            }
        }
    }
    admitted
}

/// The user's Agent Harbor configuration directories as `env` resolves
/// them: exactly the ones every full sandbox seals read-only
/// (`agent_harbor_protected_config`'s `config_dirs`:
/// `$XDG_CONFIG_HOME/agent-harbor`, default `~/.config/agent-harbor`; an
/// empty or relative value is skipped), so the file is read from where no
/// workload can write it.
fn user_config_dirs(env: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    agent_harbor_protected_config(StatePlatform::Linux, env, None, None).config_dirs
}

/// The private destinations the user lists in [`USER_FILE_NAME`] in their
/// Agent Harbor configuration directory (resolved through `env`, as the
/// sandbox resolves the directory it seals): none when the file is absent.
///
/// ```toml
/// # Destinations on the host's LAN that sandboxes may reach.
/// destinations = ["192.168.1.7:11434", "10.20.0.0/16", "llm.lan:11434"]
/// ```
///
/// # Errors
///
/// [`Error::Config`] naming the file when it cannot be read, is not a
/// regular file owned by this user (or root), is writable by its group or
/// by others (someone else could widen every sandbox's reach), is larger
/// than 64 KiB, is not TOML, holds a key other than `destinations`, or
/// lists an entry [`PrivateDestination::from_str`] refuses. The launch must
/// not run then: the user asked for something it cannot tell apart.
pub fn from_user_config(env: &dyn Fn(&str) -> Option<OsString>) -> Result<Vec<PrivateDestination>> {
    let mut destinations = Vec::new();
    for dir in user_config_dirs(env) {
        destinations.extend(from_file(&dir.join(USER_FILE_NAME))?);
    }
    Ok(destinations)
}

/// The private destinations `path` lists (see [`from_user_config`]).
pub(crate) fn from_file(path: &Path) -> Result<Vec<PrivateDestination>> {
    let refuse = |why: String| {
        Error::Config(format!(
            "the sandbox's private destinations in {}: {why}",
            path.display()
        ))
    };
    // Opened first and checked through the descriptor, so what is checked is
    // what is read. A symbolic link is followed (a configuration manager may
    // link the file into a store root owns); its target is what is checked.
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(refuse(format!("cannot be opened: {e}"))),
    };
    let metadata = file.metadata().map_err(|e| refuse(format!("cannot be inspected: {e}")))?;
    if !metadata.file_type().is_file() {
        return Err(refuse("not a regular file".to_string()));
    }
    let euid = nix::unistd::geteuid().as_raw();
    if metadata.uid() != euid && metadata.uid() != 0 {
        return Err(refuse(format!(
            "owned by uid {}, neither this user ({euid}) nor root",
            metadata.uid()
        )));
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(refuse(format!(
            "writable by its group or by others (mode {:o}); make it writable by its owner \
             alone",
            metadata.mode() & 0o7777
        )));
    }
    if metadata.len() > USER_FILE_MAX_BYTES {
        return Err(refuse(format!(
            "{} bytes, more than the {USER_FILE_MAX_BYTES} accepted",
            metadata.len()
        )));
    }
    let mut text = String::new();
    file.by_ref()
        .take(USER_FILE_MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| refuse(format!("cannot be read: {e}")))?;
    parse_user_file(&text).map_err(refuse)
}

/// The destinations a [`USER_FILE_NAME`] text lists, or why it is refused.
fn parse_user_file(text: &str) -> std::result::Result<Vec<PrivateDestination>, String> {
    let table = text.parse::<toml::Table>().map_err(|e| format!("not TOML: {e}"))?;
    if let Some(key) = table.keys().find(|key| key.as_str() != "destinations") {
        return Err(format!("unknown key {key:?} (only `destinations` is read)"));
    }
    let Some(entries) = table.get("destinations") else {
        return Ok(Vec::new());
    };
    let entries = entries
        .as_array()
        .ok_or_else(|| "`destinations` is not a list of strings".to_string())?;
    entries
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .ok_or_else(|| format!("{entry} in `destinations` is not a string"))?
                .parse::<PrivateDestination>()
                .map_err(|e| e.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::process::slirp4netns_host_reach::{HostReachPolicy, Transport};

    fn parse(text: &str) -> Result<PrivateDestination> {
        text.parse()
    }

    fn network(cidr: &str) -> EgressNetwork {
        let (addr, prefix) = cidr.split_once('/').expect("a CIDR block");
        EgressNetwork::new(
            addr.parse().expect("an address"),
            prefix.parse().expect("a prefix"),
        )
        .expect("a valid range")
    }

    /// Each spelling a user writes reads as the destination it names.
    #[test]
    fn private_destinations_are_read_in_every_spelling() {
        let cases = [
            (
                "10.20.0.0/16",
                PrivateDestination::Range(network("10.20.0.0/16")),
            ),
            (
                " 192.168.1.7 ",
                PrivateDestination::Range(network("192.168.1.7/32")),
            ),
            (
                "fd12:3456::/48",
                PrivateDestination::Range(network("fd12:3456::/48")),
            ),
            (
                "198.51.100.0/24",
                PrivateDestination::Range(network("198.51.100.0/24")),
            ),
            (
                "192.168.1.7:11434",
                PrivateDestination::Service("192.168.1.7:11434".parse().expect("socket")),
            ),
            (
                "[fd12::7]:8443",
                PrivateDestination::Service("[fd12::7]:8443".parse().expect("socket")),
            ),
            (
                "LLM.lan:11434",
                PrivateDestination::NamedService {
                    name: "llm.lan".to_string(),
                    port: 11434,
                },
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(parse(text).expect(text), expected, "{text}");
        }
    }

    /// What no entry may open, and what is not a destination at all, is
    /// refused with a message naming the entry.
    #[test]
    fn private_destinations_refuse_what_no_entry_opens() {
        for text in [
            "127.0.0.1",
            "127.0.0.0/8",
            "[::1]:8080",
            "::ffff:127.0.0.1",
            "0.0.0.0/8",
            "169.254.169.254",
            "169.254.169.254:80",
            "[fd00:ec2::254]:80",
            "100.100.100.200",
            "169.254.0.0/16",
            "fe80::/10",
            "[fe80::1]:22",
            "0.0.0.0/0",
            "::/0",
            "",
            "   ",
            "10.0.0.1/33",
            "10.0.0.1/8",
            "10.0.0.1:0",
            "llm.lan",
            "llm.lan:0",
            "llm.lan:70000",
            "llm_lan:80",
            "-llm.lan:80",
            "llm..lan:80",
            "http://llm.lan:80",
        ] {
            let error = parse(text).expect_err(text).to_string();
            assert!(error.contains("private destination"), "{text:?}: {error}");
        }
    }

    /// A range is admitted whole and a service at its port alone; the
    /// policy still refuses the rest of the LAN, and a name that resolves to
    /// the loopback admits nothing there.
    #[test]
    fn private_destinations_admit_exactly_what_they_name() {
        let destinations = [
            parse("10.20.0.0/16").expect("range"),
            parse("192.168.1.7:11434").expect("service"),
            parse("localhost:8080").expect("named service"),
        ];
        let policy = HostReachPolicy::new(vec![], vec![], vec![], admissions(&destinations));
        let check = |destination: &str, transport| {
            policy.check(destination.parse().expect("socket address"), transport)
        };
        for transport in [Transport::Tcp, Transport::Udp] {
            assert_eq!(check("10.20.3.4:443", transport), Ok(()));
            assert_eq!(check("192.168.1.7:11434", transport), Ok(()));
            assert_eq!(check("192.168.1.7:22", transport), Err(Refusal::Private));
            assert_eq!(check("192.168.1.8:11434", transport), Err(Refusal::Private));
            assert_eq!(check("10.21.0.1:443", transport), Err(Refusal::Private));
            assert_eq!(check("127.0.0.1:8080", transport), Err(Refusal::Loopback));
        }
        assert!(
            admissions(&[parse("no-such-host.invalid:80").expect("named")]).is_empty(),
            "a name that does not resolve admits nothing"
        );
    }

    /// An LLM endpoint's base URL names the service to admit, at its port or
    /// its scheme's; the host's loopback, slirp4netns's aliases, link-local
    /// and metadata endpoints, and what is not an `http(s)` URL, name none.
    #[test]
    fn private_destinations_come_from_llm_endpoint_urls() {
        let cases = [
            ("http://192.168.1.50:11434/v1", "192.168.1.50:11434"),
            ("  https://LLM.corp.example/v1/  ", "llm.corp.example:443"),
            ("http://user:secret@10.1.2.3/api?x=1", "10.1.2.3:80"),
            ("HTTP://[fd12::7]:8443/", "[fd12::7]:8443"),
            ("https://[fd12::8]", "[fd12::8]:443"),
            ("https://api.anthropic.com", "api.anthropic.com:443"),
        ];
        for (url, expected) in cases {
            assert_eq!(
                PrivateDestination::from_endpoint_url(url),
                Some(parse(expected).expect(expected)),
                "{url}"
            );
        }
        for url in [
            "http://10.0.2.2:8080/v1",
            "http://10.0.2.3:53",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:3000/v1",
            "http://llm.localhost:3000/v1",
            "http://169.254.169.254/latest/meta-data",
            "http://[fe80::1]:80/",
            "http://[fd00:ec2::254]/",
            "ftp://files.example",
            "unix:///run/llm.sock",
            "not a url",
            "http://",
            "http://host:notaport/",
            "http://[fd12::7/",
        ] {
            assert_eq!(PrivateDestination::from_endpoint_url(url), None, "{url}");
        }
    }

    fn write_user_file(dir: &Path, text: &str, mode: u32) -> PathBuf {
        let config = dir.join("agent-harbor");
        std::fs::create_dir_all(&config).expect("config dir");
        let path = config.join(USER_FILE_NAME);
        std::fs::write(&path, text).expect("user file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    /// The user's file is found through `XDG_CONFIG_HOME`, else `HOME`, and
    /// read; an absent file lists nothing.
    #[test]
    fn private_destinations_are_read_from_the_users_configuration() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let env = |key: &str| match key {
            "XDG_CONFIG_HOME" => Some(config.clone().into_os_string()),
            "HOME" => Some(dir.path().join("home").into_os_string()),
            _ => None,
        };
        assert_eq!(from_user_config(&env).expect("absent file"), vec![]);
        write_user_file(
            &config,
            "# LAN services\ndestinations = [\"192.168.1.7:11434\", \"10.20.0.0/16\"]\n",
            0o600,
        );
        assert_eq!(
            from_user_config(&env).expect("the user's file"),
            vec![
                parse("192.168.1.7:11434").expect("service"),
                parse("10.20.0.0/16").expect("range"),
            ]
        );
        let home_only = |key: &str| match key {
            "HOME" => Some(dir.path().join("home").into_os_string()),
            "XDG_CONFIG_HOME" => Some(OsString::from("relative/config")),
            _ => None,
        };
        write_user_file(
            &dir.path().join("home").join(".config"),
            "destinations = [\"10.30.0.0/16\"]\n",
            0o644,
        );
        assert_eq!(
            from_user_config(&home_only).expect("the file under HOME"),
            vec![parse("10.30.0.0/16").expect("range")]
        );
        assert_eq!(from_user_config(&|_: &str| None).expect("no home"), vec![]);
    }

    /// A file someone else could have written, or one that does not say
    /// clearly what it admits, refuses the launch, naming the file.
    #[test]
    fn private_destinations_refuse_a_file_they_cannot_trust() {
        let dir = tempfile::tempdir().expect("tempdir");
        let refused = |text: &str, mode: u32| {
            let path = write_user_file(dir.path(), text, mode);
            let error = from_file(&path).expect_err(text).to_string();
            assert!(error.contains(USER_FILE_NAME), "{text:?} {mode:o}: {error}");
            error
        };
        let fine = "destinations = [\"10.20.0.0/16\"]\n";
        assert!(refused(fine, 0o620).contains("writable by its group"));
        assert!(refused(fine, 0o602).contains("writable by its group or by others"));
        assert!(refused("destinations = \"10.20.0.0/16\"\n", 0o600).contains("not a list"));
        assert!(refused("destinations = [10]\n", 0o600).contains("not a string"));
        assert!(refused("destination = [\"10.20.0.0/16\"]\n", 0o600).contains("unknown key"));
        assert!(refused("destinations = [\n", 0o600).contains("not TOML"));
        assert!(
            refused("destinations = [\"169.254.169.254\"]\n", 0o600).contains("metadata"),
            "an entry no file may open"
        );
        let large = format!("# {}\n", "x".repeat(USER_FILE_MAX_BYTES as usize));
        assert!(refused(&large, 0o600).contains("more than"));

        let path = write_user_file(dir.path(), fine, 0o600);
        if nix::unistd::geteuid().is_root() {
            // Owned by another user: only root can make one here.
            nix::unistd::chown(&path, Some(nix::unistd::Uid::from_raw(12_345)), None)
                .expect("chown");
            let error = from_file(&path).expect_err("another user's file").to_string();
            assert!(error.contains("owned by uid 12345"), "{error}");
        }
        let link = dir.path().join("link.toml");
        std::fs::remove_file(&path).expect("remove");
        std::fs::create_dir(&path).expect("a directory in its place");
        std::os::unix::fs::symlink(&path, &link).expect("symlink");
        let error = from_file(&link).expect_err("a directory").to_string();
        assert!(error.contains("not a regular file"), "{error}");
    }
}
