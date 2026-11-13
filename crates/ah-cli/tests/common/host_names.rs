// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private name service for one process under test ([`HostNames`]), for
//! the remote LLM proxy's sandboxed-launch tests (FC8, decision Q93 in
//! `specs/Remote-LLM-Proxy.md`).

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Stdio;

/// A name service of its own for one `ah` process, standing in for the way
/// a device knows its proxy host by a name only the device's own name
/// service resolves: a `.local` name answered by mDNS through `nscd`, or an
/// `/etc/hosts` entry (FC8, decision Q93). The sandbox `ah` launches resolves
/// names through its own filtering resolver instead.
///
/// `ah` runs in a user and mount namespace of its own (`unshare`, without
/// privileges; the test's user is mapped back to itself) in which
/// `/etc/hosts` holds the names, `/etc/nsswitch.conf` looks host names up in
/// `files` and `dns` only, and
/// `/run/nscd` is empty, so this host's `nscd`, which reads the real
/// `/etc/hosts`, is not consulted. The network namespace is this host's, and
/// nothing outside the new namespaces changes.
pub struct HostNames {
    dir: tempfile::TempDir,
}

/// The `sh` script that installs [`HostNames`] in the new mount namespace,
/// then maps the test's user back to itself and runs the command.
const HOST_NAMES_SCRIPT: &str = r#"set -e
mount --bind "$1" /etc/hosts
mount --bind "$2" /etc/nsswitch.conf
if [ -d /run/nscd ]; then mount --bind "$3" /run/nscd; fi
uid="$4"; gid="$5"
shift 5
exec unshare --user --map-user="$uid" --map-group="$gid" -- "$@""#;

impl HostNames {
    /// Names `entries` (name, address), and `localhost`.
    pub fn new(entries: &[(&str, std::net::IpAddr)]) -> Self {
        let dir = tempfile::tempdir().expect("host names dir");
        let mut hosts = String::from("127.0.0.1 localhost\n::1 localhost\n");
        for (name, address) in entries {
            hosts.push_str(&format!("{address} {name}\n"));
        }
        std::fs::write(dir.path().join("hosts"), hosts).expect("hosts");
        // This host's databases, but host names from `files` and `dns` only
        // (a `resolve` or `mdns` module would answer from the real files).
        let nsswitch = std::fs::read_to_string("/etc/nsswitch.conf").unwrap_or_default();
        let mut nsswitch: String = nsswitch
            .lines()
            .filter(|line| !line.trim_start().starts_with("hosts:"))
            .map(|line| format!("{line}\n"))
            .collect();
        nsswitch.push_str("hosts: files dns\n");
        std::fs::write(dir.path().join("nsswitch.conf"), nsswitch).expect("nsswitch.conf");
        std::fs::create_dir_all(dir.path().join("no-nscd")).expect("no-nscd");
        Self { dir }
    }

    /// `program` run under these names.
    pub fn command(&self, program: &Path) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("unshare");
        command
            .args(["--user", "--map-root-user", "--mount", "--", "sh", "-c"])
            .arg(HOST_NAMES_SCRIPT)
            .arg("sh")
            .arg(self.dir.path().join("hosts"))
            .arg(self.dir.path().join("nsswitch.conf"))
            .arg(self.dir.path().join("no-nscd"))
            // SAFETY: getuid and getgid cannot fail and touch no memory.
            .arg(unsafe { libc::getuid() }.to_string())
            .arg(unsafe { libc::getgid() }.to_string())
            .arg(program);
        command
    }
}

/// Whether `ah` (`ah_bin`) can run its Linux namespace sandbox under
/// `names`: the nested namespaces [`HostNames`] needs, and the sandbox inside
/// them, probed with the real tool (`ah sandbox -- true`).
pub async fn sandbox_available_under(names: &HostNames, ah_bin: &Path) -> Result<(), String> {
    // Probed in an empty scratch directory with its own cache root: from
    // the test's working directory (inside the agent-harbor checkout) the
    // probe prepared a Git worktree of the checkout in the developer's
    // `~/.cache/ah/git-worktrees`, which a killed probe left behind.
    let scratch = tempfile::tempdir().map_err(|error| format!("scratch directory: {error}"))?;
    let out = names
        .command(ah_bin)
        .args(["sandbox", "--", "true"])
        .current_dir(scratch.path())
        .env("AH_CACHE_HOME", scratch.path().join("cache"))
        .env("XDG_CACHE_HOME", scratch.path().join("cache"))
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| format!("`unshare` cannot be run: {error}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .lines()
            .last()
            .unwrap_or_default()
            .to_string())
    }
}

/// A non-loopback IPv4 address of this host, from `ip -4 -o addr show`, for
/// a test service the Linux sandbox reaches through its slirp4netns uplink
/// as it would a host on the network (slirp does not forward the sandbox's
/// connections to this host's `127/8`). An address of a local bridge
/// (`docker0`, `virbr0`, `incusbr0`, `br-…`) is preferred, so the test's
/// listeners are not offered on a physical network.
pub fn non_loopback_host_ipv4() -> Option<std::net::Ipv4Addr> {
    let out = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .reliable_output()
        .ok()?;
    let addresses: Vec<(String, std::net::Ipv4Addr)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            // "<index>: <interface>    inet <address>/<prefix> ..."
            let mut words = line.split_whitespace().skip(1);
            let interface = words.next()?.to_string();
            words.find(|word| *word == "inet")?;
            let address: std::net::Ipv4Addr = words.next()?.split('/').next()?.parse().ok()?;
            (!address.is_loopback()).then_some((interface, address))
        })
        .collect();
    let bridge = |name: &str| {
        ["docker", "virbr", "incusbr", "lxdbr", "br-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    };
    addresses
        .iter()
        .find(|(interface, _)| bridge(interface))
        .or_else(|| addresses.first())
        .map(|(_, address)| *address)
}
