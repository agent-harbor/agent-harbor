// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The QEMU/KVM guest provisioner (Batch K2c-2, `specs/Executor-Enrollment.md`
//! §3.1.1, decisions D1, D2, D7, D8 and D10): one microVM per session on a
//! managed host configured with `enrollment.session-runtime = "guest"`.
//!
//! # What a guest is
//!
//! Each guest is a QEMU process with KVM acceleration (D1: `/dev/kvm` is
//! required; there is no emulated fallback), booted from a **QCOW2 overlay**
//! on the session's starting-point image (D10: the Layer 4 branch image, or
//! the Layer 3 project or Layer 2 AH base image when no newer layer exists;
//! today the configured `[enrollment.guest] image`). Its VM directory on the
//! host (`<guests-dir>/ah-guest-<session>/`, mode 0700) is controller data
//! and holds everything the guest owns on the host:
//!
//! | File | What |
//! |------|------|
//! | `handle.json` | how to reach and destroy it ([`super::provisioner::GuestHandle`]) |
//! | `keys/` | the host's key for this guest alone, the pinned host key, and the guest's pre-generated host key |
//! | `disk.qcow2` | the guest's disk: an overlay on the image, never shared |
//! | `seed.iso` | the cloud-init NoCloud seed (the guest's host key and the authorized key) |
//! | `qmp.sock`, `qemu.pid`, `pasta.pid`, `launch.log` | the running VM |
//! | `memory.sealed` | its memory while suspended, sealed under a key only the daemon's memory holds |
//!
//! Tearing the guest down stops it and removes the directory: the key, the
//! overlay, the seed and any suspended memory go with it (D2, D8).
//!
//! # What a guest is not given
//!
//! - **No shared filesystem.** No `-virtfs`, no virtio-fs, no host directory
//!   of any kind: the workspace lives in the guest (D3, D10).
//! - **No serial console.** `-nodefaults` and no `-serial`: nothing the guest
//!   prints accumulates on the host.
//! - **No route to the host (D7).** QEMU runs inside a network namespace of
//!   its own made by `pasta` (passt) with `--no-map-gw` and every automatic
//!   port forward off (`-T none -U none -u none`): the namespace's loopback
//!   is its own, the gateway is not mapped to the host's loopback, and the
//!   only port forwarded in is the guest's SSH port, bound on the host's
//!   `127.0.0.1` only. Inside the namespace QEMU's user-mode network (SLIRP)
//!   gives the guest its address; `10.0.2.2` there is the namespace, where
//!   nothing listens but QEMU's forward to the guest's own SSH server.
//!   Ordinary internet egress stays open.
//! - **No way to the host's other addresses either.** `pasta` carries the
//!   namespace's connections out through sockets of its own on the host, and
//!   a host socket reaches every address the host has: a service bound to
//!   the wildcard (`0.0.0.0`, `[::]`) answers on the host's bridge, VPN and
//!   extra loopback addresses too (the outbound interface's own addresses
//!   are copied into the namespace, so they are the namespace's). `pasta`'s
//!   outbound sockets are therefore bound to the host's outbound interface
//!   (`--outbound-if4`/`--outbound-if6`, `SO_BINDTODEVICE`): what they reach
//!   is what leaves through that interface, never a local delivery. An
//!   address family without a default route is switched off in the
//!   namespace, and a host with no default route at all gets no guest (fail
//!   closed). The guest's name lookups (which QEMU sends to the host's
//!   first resolver, from inside the namespace) are mapped by `pasta` to a
//!   resolver reached through the outbound interface too (`--dns-forward`,
//!   `--dns-host`, port 53 only): `[enrollment.guest] dns-server`, else the
//!   host's first resolver that is not one of its own addresses (a host
//!   whose only resolver is local, a stub such as WSL's or a bridge's DNS
//!   proxy, needs `dns-server`; one whose `/etc/resolv.conf` names a
//!   loopback stub such as `127.0.0.53` gives its guests no DNS through
//!   QEMU's user network at all, since that address is the namespace's own).
//! - **Nothing it can use against another guest.** Each guest has its own
//!   namespace, its own key and its own pinned host key.
//!
//! # Why a launcher of its own
//!
//! `ah_vm::backends::qemu_kvm::QemuKvmOrchestrator` is not used: it starts
//! QEMU with `-daemonize` (a guest's QEMU is the foreground command of
//! `pasta`, which relays the namespace's traffic only while that command
//! runs), talks to the human monitor (suspend needs QMP, for `getfd` and
//! `migrate fd:`), writes the serial console to a file and shares host
//! directories with `-virtfs` (a guest has neither), and lets the guest
//! generate its own SSH host key (a guest's is injected and pinned). Making
//! those options would change how the orchestrator launches the VMs its
//! existing users run; consolidating the shared parts is proposed in
//! `issues/2026-11-20-the-guest-session-qemu-launcher-duplicates-part-of-ah-vms-qemu-kvm-orchestrator.org`.
//!
//! # The pinned host key (D2)
//!
//! The guest's SSH host key is generated on the host before the guest boots
//! ([`super::provisioner::GuestKeys::pregenerate_host_key`]) and injected
//! through cloud-init (`ssh_keys`), so the host pins it from the very first
//! connection: a guest presenting any other key is never talked to.
//!
//! # Suspend to disk
//!
//! A finished session's idle guest is suspended with QEMU's migration, and
//! resumed with an incoming migration: its memory, so its persistent runner
//! and everything the runner holds, survive. A resumed guest gets a new
//! forwarded port.
//!
//! **The memory never reaches the host's disk in plaintext.** It holds the
//! session bundle (the run's credentials, the SDK and recording-upload
//! tokens, on the guest's tmpfs) and whatever the agent kept in memory, so
//! QEMU migrates to a pipe it is handed over QMP (`getfd`, then
//! `migrate fd:`), and the daemon seals what comes out of it into
//! `memory.sealed` (`super::sealed_memory`: XChaCha20-Poly1305 records under
//! a fresh key per suspend). The key lives only in this provisioner's memory;
//! resuming opens the file into the pipe QEMU's deferred incoming migration
//! reads (`-incoming defer`, `getfd`, `migrate-incoming fd:`).
//!
//! **A daemon restart loses the key, so the guest is cold-booted.** A
//! suspended guest whose key is gone (its daemon restarted), or whose sealed
//! memory does not open, is booted again from its disk (the overlay keeps
//! everything the guest wrote to it; the guest's journaling filesystem
//! recovers as after a power cut, and what it had not written back yet is
//! lost), and the sealed memory is discarded. The router finds no runner
//! serving in it and primes a new one with a bundle without credentials (the
//! session's run is over): the finished session's diff, files and other
//! post-run surfaces are served again.
//!
//! **What the guest's disk holds.** The overlay is the guest's own block
//! device (D3): the workspace, and what the session's agent writes to its
//! home, which includes the credential files of its run
//! (`ExecuteAgent.credential_files`, written into the agent's home by the
//! guest's executor). Those therefore sit, as the guest wrote them, in the
//! overlay inside the guest's VM directory (mode 0700, controller data) for
//! as long as the guest lives, and go with it at teardown. The bundle itself
//! (and the credential variables) lives on the guest's tmpfs only. Keeping
//! the agent's credential files off the guest's disk too is the image's job
//! (K2d: the agent's credential paths on tmpfs).
//!
//! References:
//! - QEMU invocation: <https://www.qemu.org/docs/master/system/invocation.html>
//! - QMP: <https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html>
//! - Migration to a file: <https://www.qemu.org/docs/master/devel/migration/main.html>
//! - passt/pasta: <https://passt.top/builds/latest/web/passt.1.html>
//! - cloud-init NoCloud: <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
//! - cloud-init `ssh_keys`: <https://cloudinit.readthedocs.io/en/latest/reference/modules.html#ssh>

use std::collections::HashMap;
use std::os::fd::AsFd as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_executor_control_proto::PullRpcError;
use ah_executor_control_proto::guest::{
    GUEST_PROTOCOL_VERSION, GuestReply, GuestRequest, is_safe_session_component,
};
use ah_vault_crypto::SymmetricKey;
use async_trait::async_trait;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tracing::{info, warn};

use super::config::GuestRuntimeConfig;
use super::provisioner::{
    GuestEndpoint, GuestHandle, GuestKeys, GuestProvisioner, GuestSpec, SshEndpoint,
    create_private_dir, guest_name, persist_handle, persisted_handles,
};
use super::sealed_memory::{SealedWriter, unseal};

/// The guest's overlay, inside its VM directory.
pub const DISK_FILE: &str = "disk.qcow2";
/// The cloud-init seed, inside its VM directory.
pub const SEED_FILE: &str = "seed.iso";
/// The QMP socket, inside its VM directory.
pub const QMP_SOCKET: &str = "qmp.sock";
/// QEMU's pid file, inside its VM directory.
pub const QEMU_PID_FILE: &str = "qemu.pid";
/// `pasta`'s pid, inside its VM directory.
pub const PASTA_PID_FILE: &str = "pasta.pid";
/// What `pasta` and QEMU wrote to their standard error (bounded: they print
/// little, and the guest's console goes nowhere).
pub const LAUNCH_LOG: &str = "launch.log";
/// A suspended guest's memory, sealed (`super::sealed_memory`), inside its
/// VM directory.
pub const MEMORY_STATE_FILE: &str = "memory.sealed";
/// The name QEMU knows the migration pipe by (QMP `getfd`).
const MIGRATION_FD_NAME: &str = "ah-guest-memory";

/// The default number of vCPUs a guest gets.
const DEFAULT_CPUS: u32 = 2;
/// The default memory a guest gets.
const DEFAULT_MEMORY_MB: u64 = 2048;
/// How long a suspend may take to write the guest's memory.
const SUSPEND_TIMEOUT: Duration = Duration::from_secs(300);
/// The longest a Unix socket path may be (`sun_path` is 108 bytes with its
/// terminator on Linux).
const MAX_SOCKET_PATH: usize = 107;
/// The session id length the probe budgets the sockets' paths for (a UUID
/// and a short prefix); a longer one is refused at launch only when its
/// sockets' paths would not fit.
const BUDGETED_SESSION_ID_LEN: usize = 40;

/// How the QEMU/KVM provisioner is configured (`[enrollment.guest]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuGuestOptions {
    /// Where the guests' VM directories live.
    pub guests_dir: PathBuf,
    /// The image guests boot from when the starting point names none.
    pub image: Option<PathBuf>,
    pub cpus: u32,
    pub memory_mb: u64,
    /// The overlay's virtual size; `None` (or smaller than the image) keeps
    /// the image's.
    pub disk_gb: Option<u64>,
    /// The account the host reaches the guest as.
    pub ssh_user: String,
    /// How long a new or resumed guest may take to answer.
    pub boot_timeout: Duration,
    /// The DNS server the guest's lookups go to (see [`dns_mapping`]).
    pub dns_server: Option<std::net::IpAddr>,
    /// The guest's `ah`, when not the image's default (`ah` on its `PATH`).
    pub program: Option<String>,
    /// The runner's root and state directories in the guest, when not the
    /// defaults.
    pub runner_dirs: Option<(String, String)>,
}

impl QemuGuestOptions {
    /// The options `config` selects; `default_guests_dir` when it names no
    /// `guests-dir`.
    pub fn from_config(config: &GuestRuntimeConfig, default_guests_dir: PathBuf) -> Self {
        Self {
            guests_dir: config.guests_dir.clone().unwrap_or(default_guests_dir),
            image: config.image.as_deref().map(PathBuf::from),
            cpus: config.cpus.unwrap_or(DEFAULT_CPUS),
            memory_mb: config.memory_mb.unwrap_or(DEFAULT_MEMORY_MB),
            disk_gb: config.disk_gb,
            ssh_user: config.ssh_user.clone(),
            boot_timeout: config.boot_timeout,
            dns_server: config.dns_server,
            program: None,
            runner_dirs: None,
        }
    }
}

/// The host programs the provisioner runs, resolved on `PATH`.
#[derive(Debug, Clone)]
struct QemuTools {
    qemu: PathBuf,
    qemu_img: PathBuf,
    pasta: PathBuf,
    seed: SeedTool,
}

/// What writes the cloud-init seed ISO.
#[derive(Debug, Clone)]
enum SeedTool {
    /// `cloud-localds <iso> <user-data> <meta-data>`.
    CloudLocalds(PathBuf),
    /// `genisoimage`, `mkisofs` or `xorrisofs`, which share the arguments.
    Mkisofs(PathBuf),
}

/// The QEMU system emulator for this host's architecture.
pub fn qemu_system_binary() -> String {
    format!("qemu-system-{}", std::env::consts::ARCH)
}

fn resolve_tools() -> Result<QemuTools, String> {
    let find = |name: &str| which::which(name).map_err(|_| format!("`{name}` is not on PATH"));
    let seed = if let Ok(path) = which::which("cloud-localds") {
        SeedTool::CloudLocalds(path)
    } else if let Some(path) = ["genisoimage", "mkisofs", "xorrisofs"]
        .iter()
        .find_map(|name| which::which(name).ok())
    {
        SeedTool::Mkisofs(path)
    } else {
        return Err(
            "no cloud-init seed tool is on PATH (cloud-localds, genisoimage, mkisofs or xorrisofs)"
                .to_string(),
        );
    };
    Ok(QemuTools {
        qemu: find(&qemu_system_binary())?,
        qemu_img: find("qemu-img")?,
        pasta: find("pasta")?,
        seed,
    })
}

/// The host interfaces a guest's traffic leaves through: the one of the
/// host's first IPv4 default route and the one of its first IPv6 default
/// route (lowest metric first, as the kernel picks them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboundInterfaces {
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
}

impl OutboundInterfaces {
    /// This host's, from `/proc/net/route` and `/proc/net/ipv6_route`.
    pub fn of_host() -> Self {
        Self {
            ipv4: std::fs::read_to_string("/proc/net/route")
                .ok()
                .and_then(|table| default_route_interface_v4(&table)),
            ipv6: std::fs::read_to_string("/proc/net/ipv6_route")
                .ok()
                .and_then(|table| default_route_interface_v6(&table)),
        }
    }

    /// The interfaces, or why no guest may be started (fail closed: without
    /// an outbound interface to bind to, `pasta`'s sockets would reach the
    /// host's own addresses).
    pub fn require(self) -> Result<Self, String> {
        if self.ipv4.is_none() && self.ipv6.is_none() {
            return Err(
                "this host has no default route, so a guest's traffic could not be kept to its                  outbound interface"
                    .to_string(),
            );
        }
        Ok(self)
    }
}

/// An interface name the kernel could have made (`IFNAMSIZ`, no
/// separators): anything else from a route table is not used.
fn plausible_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && name != "lo"
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@'))
}

/// The interface of the IPv4 default route with the lowest metric in a
/// `/proc/net/route` table (`Iface Destination Gateway Flags RefCnt Use
/// Metric Mask ...`, hexadecimal; see `proc(5)`).
pub fn default_route_interface_v4(table: &str) -> Option<String> {
    const RTF_UP: u32 = 0x0001;
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (iface, destination, flags, metric, mask) = (
                fields.first()?,
                fields.get(1)?,
                fields.get(3)?,
                fields.get(6)?,
                fields.get(7)?,
            );
            let flags = u32::from_str_radix(flags, 16).ok()?;
            (*destination == "00000000"
                && *mask == "00000000"
                && flags & RTF_UP != 0
                && plausible_interface(iface))
            .then(|| {
                (
                    metric.parse::<u32>().unwrap_or(u32::MAX),
                    (*iface).to_string(),
                )
            })
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, iface)| iface)
}

/// The interface of the IPv6 default route with the lowest metric in a
/// `/proc/net/ipv6_route` table (`dest dest_len src src_len next_hop metric
/// refcnt use flags device`, hexadecimal), reject routes left out.
pub fn default_route_interface_v6(table: &str) -> Option<String> {
    const RTF_UP: u32 = 0x0001;
    const RTF_REJECT: u32 = 0x0200;
    table
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 10 {
                return None;
            }
            let flags = u32::from_str_radix(fields[8], 16).ok()?;
            let metric = u32::from_str_radix(fields[5], 16).unwrap_or(u32::MAX);
            (fields[0].bytes().all(|byte| byte == b'0')
                && fields[1] == "00"
                && flags & RTF_UP != 0
                && flags & RTF_REJECT == 0
                && plausible_interface(fields[9]))
            .then(|| (metric, fields[9].to_string()))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, iface)| iface)
}

/// The nameservers of a `resolv.conf`, in order.
fn nameservers(resolv_conf: &str) -> Vec<std::net::IpAddr> {
    resolv_conf
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("nameserver"))
                .then(|| words.next()?.split('%').next()?.parse().ok())
                .flatten()
        })
        .collect()
}

/// How the namespace's DNS reaches a resolver: `pasta` maps what is sent to
/// `forward` (port 53) to `host` (`--dns-forward`, `--dns-host`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsMapping {
    pub forward: std::net::IpAddr,
    pub host: std::net::IpAddr,
}

/// The namespace's DNS mapping, or `None` when the guest cannot resolve
/// names through `pasta`.
///
/// QEMU's user network answers the guest's lookups by asking the first
/// resolver of the host's `/etc/resolv.conf` (`etc_resolv`), from inside the
/// namespace: that is `forward`. Since `pasta`'s outbound sockets are bound
/// to the outbound interface, a resolver on one of the host's own addresses
/// (`host_local`: a stub on the loopback, a DNS proxy on a bridge) is out of
/// reach, so the lookups are mapped to `host`: the configured
/// `[enrollment.guest] dns-server`, else the first resolver of the host's
/// `/etc/resolv.conf` or of systemd-resolved's upstream list
/// (`resolved_resolv`) that is not a host address. A loopback `forward`
/// (`127.0.0.53`) never leaves the namespace, so it gets no mapping.
pub fn dns_mapping(
    etc_resolv: &str,
    resolved_resolv: Option<&str>,
    configured: Option<std::net::IpAddr>,
    host_local: &[std::net::IpAddr],
    outbound: &OutboundInterfaces,
) -> Option<DnsMapping> {
    let enabled = |address: &std::net::IpAddr| match address {
        std::net::IpAddr::V4(_) => outbound.ipv4.is_some(),
        std::net::IpAddr::V6(_) => outbound.ipv6.is_some(),
    };
    let forward = nameservers(etc_resolv).into_iter().next().filter(|address| {
        !address.is_loopback() && !address.is_unspecified() && enabled(address)
    })?;
    let host = configured.filter(|address| enabled(address)).or_else(|| {
        nameservers(etc_resolv)
            .into_iter()
            .chain(resolved_resolv.map(nameservers).unwrap_or_default())
            .find(|address| {
                !address.is_loopback()
                    && !address.is_unspecified()
                    && !host_local.contains(address)
                    && enabled(address)
            })
    })?;
    Some(DnsMapping { forward, host })
}

/// Every address of this host's interfaces.
fn host_local_addresses() -> Vec<std::net::IpAddr> {
    nix::ifaddrs::getifaddrs()
        .map(|addresses| {
            addresses
                .filter_map(|interface| interface.address)
                .filter_map(|address| {
                    address.as_sockaddr_in().map(|v4| std::net::IpAddr::V4(v4.ip())).or_else(|| {
                        address.as_sockaddr_in6().map(|v6| std::net::IpAddr::V6(v6.ip()))
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The `pasta` arguments that put a guest's QEMU in a network namespace of
/// its own (D7), forwarding only the host's `127.0.0.1:<port>` in.
///
/// - `--config-net`: give the namespace an address and a route, for egress;
/// - `--no-map-gw`: the gateway's address does not reach the host's loopback;
/// - `-T none -U none`: nothing in the namespace reaches the host's ports;
/// - `-t 127.0.0.1/<port>`: only the guest's SSH forward comes in, and only
///   from the host's loopback; `-u none`: no UDP comes in;
/// - `--outbound-if4`/`--outbound-if6`: what the namespace connects to
///   leaves through the host's outbound interface, never reaching the host's
///   own addresses; a family without an outbound interface is off
///   (`--ipv4-only`/`--ipv6-only`);
/// - `--dns-forward <forward> --dns-host <host>`: the namespace's DNS
///   (port 53, which QEMU sends to the host's first resolver) goes to a
///   resolver reached through the outbound interface ([`dns_mapping`]);
/// - `--foreground`: the process the provisioner started is `pasta` itself.
pub fn pasta_args(
    port: u16,
    outbound: &OutboundInterfaces,
    dns: Option<&DnsMapping>,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "--config-net",
        "--foreground",
        "--no-map-gw",
        "--tcp-ns",
        "none",
        "--udp-ns",
        "none",
        "--udp-ports",
        "none",
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect();
    match (&outbound.ipv4, &outbound.ipv6) {
        (Some(v4), Some(v6)) => {
            args.extend(["--outbound-if4".to_string(), v4.clone()]);
            args.extend(["--outbound-if6".to_string(), v6.clone()]);
        }
        (Some(v4), None) => {
            args.extend([
                "--outbound-if4".to_string(),
                v4.clone(),
                "--ipv4-only".to_string(),
            ]);
        }
        (None, Some(v6)) => {
            args.extend([
                "--outbound-if6".to_string(),
                v6.clone(),
                "--ipv6-only".to_string(),
            ]);
        }
        // Refused before any launch (`OutboundInterfaces::require`).
        (None, None) => {}
    }
    if let Some(dns) = dns {
        args.extend([
            "--dns-forward".to_string(),
            dns.forward.to_string(),
            "--dns-host".to_string(),
            dns.host.to_string(),
        ]);
    }
    args.extend(["--tcp-ports".to_string(), format!("127.0.0.1/{port}")]);
    args
}

/// What one QEMU launch needs.
#[derive(Debug, Clone)]
pub struct QemuLaunch<'a> {
    pub name: &'a str,
    pub guest_dir: &'a Path,
    pub cpus: u32,
    pub memory_mb: u64,
    /// The port QEMU forwards to the guest's SSH server, inside the
    /// namespace (the same number `pasta` forwards in).
    pub port: u16,
    /// Wait for an incoming migration (`-incoming defer`): the provisioner
    /// hands it the guest's unsealed memory over QMP.
    pub incoming: bool,
}

/// QEMU's arguments for one guest: KVM, its overlay and seed, user-mode
/// networking with only the SSH forward, a QMP socket, and **no** shared
/// directory, serial console, monitor or display.
pub fn qemu_args(launch: &QemuLaunch<'_>) -> Vec<String> {
    let dir = launch.guest_dir;
    let machine = if std::env::consts::ARCH == "aarch64" {
        "virt,accel=kvm"
    } else {
        "q35,accel=kvm"
    };
    let mut args: Vec<String> = vec![
        "-name".into(),
        launch.name.into(),
        "-machine".into(),
        machine.into(),
        "-cpu".into(),
        "host".into(),
        "-smp".into(),
        launch.cpus.max(1).to_string(),
        "-m".into(),
        launch.memory_mb.max(256).to_string(),
        "-nodefaults".into(),
        "-no-user-config".into(),
        "-display".into(),
        "none".into(),
        "-serial".into(),
        "none".into(),
        "-monitor".into(),
        "none".into(),
        "-drive".into(),
        format!(
            "file={},if=virtio,format=qcow2,discard=unmap",
            dir.join(DISK_FILE).display()
        ),
        "-drive".into(),
        format!(
            "file={},if=none,id=seed,media=cdrom,readonly=on,format=raw",
            dir.join(SEED_FILE).display()
        ),
    ];
    // The seed is a CD-ROM: on the AHCI controller of `q35`, on a virtio
    // SCSI controller on `virt` (which has none).
    if std::env::consts::ARCH == "aarch64" {
        args.extend(["-device".into(), "virtio-scsi-pci,id=scsi0".into()]);
        args.extend(["-device".into(), "scsi-cd,drive=seed".into()]);
    } else {
        args.extend(["-device".into(), "ide-cd,drive=seed".into()]);
    }
    args.extend([
        "-netdev".into(),
        format!("user,id=net0,hostfwd=tcp::{}-:22", launch.port),
        "-device".into(),
        "virtio-net-pci,netdev=net0".into(),
        "-device".into(),
        "virtio-rng-pci".into(),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", dir.join(QMP_SOCKET).display()),
        "-pidfile".into(),
        dir.join(QEMU_PID_FILE).display().to_string(),
    ]);
    if launch.incoming {
        // Never `file:`: the memory is sealed on disk and reaches QEMU only
        // through a pipe (see the module documentation).
        args.push("-incoming".into());
        args.push("defer".into());
    }
    args
}

/// The cloud-init user-data of a guest (`#cloud-config`, written as JSON,
/// which YAML reads unchanged, so no value can break out of its string):
/// the pre-generated host key (and no generated one), the host's key for
/// `ssh_user`, no password login.
pub fn cloud_init_user_data(
    ssh_user: &str,
    authorized_key: &str,
    host_private_key: &str,
    host_public_key: &str,
) -> String {
    let mut config = json!({
        "ssh_deletekeys": true,
        "ssh_genkeytypes": [],
        "ssh_keys": {
            "ed25519_private": host_private_key,
            "ed25519_public": host_public_key.trim(),
        },
        "ssh_pwauth": false,
        "users": [],
    });
    if ssh_user == "root" {
        config["disable_root"] = json!(false);
        config["ssh_authorized_keys"] = json!([authorized_key.trim()]);
    } else {
        config["disable_root"] = json!(true);
        config["users"] = json!([{
            "name": ssh_user,
            "lock_passwd": true,
            "shell": "/bin/sh",
            "ssh_authorized_keys": [authorized_key.trim()],
        }]);
    }
    format!(
        "#cloud-config\n{}\n",
        serde_json::to_string_pretty(&config).unwrap_or_default()
    )
}

/// The cloud-init meta-data of a guest: a fresh instance id, so cloud-init
/// runs its first-boot modules on every new guest even when the image was
/// itself made from a booted guest.
pub fn cloud_init_meta_data(name: &str, instance_id: &str) -> String {
    format!("instance-id: {instance_id}\nlocal-hostname: {name}\n")
}

/// A free TCP port on the host's loopback.
fn free_loopback_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("finding a free loopback port: {error}"))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("finding a free loopback port: {error}"))
}

/// Whether process `pid` exists (and is not a zombie).
fn process_alive(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // The state is the field after the parenthesized command name.
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X"),
        Err(_) => false,
    }
}

/// Whether process `pid`'s command line mentions `marker` (the guest's VM
/// directory): a pid file is only trusted for a process that is this guest's.
fn process_mentions(pid: u32, marker: &str) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| String::from_utf8_lossy(&raw).contains(marker))
        .unwrap_or(false)
}

/// The members of process group `pgid` (pids whose `/proc/<pid>/stat`
/// names it), zombies excluded.
fn group_members(pgid: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let (_, rest) = stat.rsplit_once(')')?;
                    let mut fields = rest.split_whitespace();
                    let state = fields.next()?;
                    // ppid, then pgrp.
                    let pgrp = fields.nth(1)?.parse::<u32>().ok()?;
                    Some(state != "Z" && state != "X" && pgrp == pgid)
                })
                .unwrap_or(false)
        })
        .collect()
}

/// The live members of a guest's process group (`pasta` and the QEMU it
/// runs: `pasta` is started as a group leader, so the group is its pid),
/// when that group is this guest's: one of its members names the guest's
/// VM directory. A process exec'ing at that instant shows no command line,
/// so the group, not one process, is what is checked.
fn guest_group(guest_dir: &Path) -> Option<(u32, Vec<u32>)> {
    let pgid = read_pid(&guest_dir.join(PASTA_PID_FILE))?;
    let members = group_members(pgid);
    let marker = guest_dir.display().to_string();
    members
        .iter()
        .any(|pid| process_mentions(*pid, &marker))
        .then_some((pgid, members))
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|pid| *pid > 1)
}

/// SIGKILL process group `pgid` (checked to be a guest's just before).
fn kill_group(pgid: u32) {
    if let Ok(pgid) = libc::pid_t::try_from(pgid) {
        // SAFETY: `kill(2)` takes plain integers and has no memory effects;
        // a negative pid names the process group.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// The last `limit` bytes of `path`, for an error message.
fn tail(path: &Path, limit: usize) -> String {
    let raw = std::fs::read(path).unwrap_or_default();
    let start = raw.len().saturating_sub(limit);
    String::from_utf8_lossy(&raw[start..]).trim().to_string()
}

/// A minimal QMP client: one connection, the capabilities handshake, then
/// one command at a time (asynchronous events are skipped).
struct Qmp {
    reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

impl Qmp {
    async fn connect(socket: &Path) -> Result<Self, String> {
        let stream = tokio::net::UnixStream::connect(socket)
            .await
            .map_err(|error| format!("connecting to QMP at {}: {error}", socket.display()))?;
        let (read, writer) = stream.into_split();
        let mut qmp = Self {
            reader: tokio::io::BufReader::new(read),
            writer,
        };
        // The greeting, then the handshake.
        qmp.read_message().await?;
        qmp.execute("qmp_capabilities", None).await?;
        Ok(qmp)
    }

    async fn read_message(&mut self) -> Result<serde_json::Value, String> {
        let mut line = String::new();
        let read = self
            .reader
            .read_line(&mut line)
            .await
            .map_err(|error| format!("reading QMP: {error}"))?;
        if read == 0 {
            return Err("QMP closed the connection".to_string());
        }
        serde_json::from_str(&line).map_err(|error| format!("unreadable QMP message: {error}"))
    }

    async fn execute(
        &mut self,
        command: &str,
        arguments: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let encoded = Self::encode(command, arguments);
        self.writer
            .write_all(encoded.as_bytes())
            .await
            .map_err(|error| format!("writing QMP: {error}"))?;
        self.reply(command).await
    }

    fn encode(command: &str, arguments: Option<serde_json::Value>) -> String {
        let mut message = json!({ "execute": command });
        if let Some(arguments) = arguments {
            message["arguments"] = arguments;
        }
        let mut encoded = message.to_string();
        encoded.push('\n');
        encoded
    }

    /// Hand QEMU `fd` under `name` (`getfd`: the descriptor travels as
    /// `SCM_RIGHTS` ancillary data of the command itself). QEMU keeps its own
    /// copy; the caller closes its one.
    async fn send_fd(&mut self, name: &str, fd: std::os::fd::BorrowedFd<'_>) -> Result<(), String> {
        use std::os::fd::AsRawFd as _;
        let encoded = Self::encode("getfd", Some(json!({ "fdname": name })));
        let bytes = encoded.as_bytes();
        let stream: &tokio::net::UnixStream = self.writer.as_ref();
        let socket = stream.as_raw_fd();
        let descriptors = [fd.as_raw_fd()];
        let sent = loop {
            stream.writable().await.map_err(|error| format!("writing QMP: {error}"))?;
            match stream.try_io(tokio::io::Interest::WRITABLE, || {
                nix::sys::socket::sendmsg::<()>(
                    socket,
                    &[std::io::IoSlice::new(bytes)],
                    &[nix::sys::socket::ControlMessage::ScmRights(&descriptors)],
                    nix::sys::socket::MsgFlags::empty(),
                    None,
                )
                .map_err(std::io::Error::from)
            }) {
                Ok(sent) => break sent,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(format!("handing QEMU a descriptor: {error}")),
            }
        };
        // The descriptor went with the first byte; the rest is plain data.
        self.writer
            .write_all(&bytes[sent..])
            .await
            .map_err(|error| format!("writing QMP: {error}"))?;
        self.reply("getfd").await.map(|_| ())
    }

    /// The answer to the command just sent (events are skipped).
    async fn reply(&mut self, command: &str) -> Result<serde_json::Value, String> {
        loop {
            let reply = self.read_message().await?;
            if let Some(result) = reply.get("return") {
                return Ok(result.clone());
            }
            if let Some(error) = reply.get("error") {
                return Err(format!("QMP {command}: {error}"));
            }
            // An event: keep reading.
        }
    }
}

/// The QEMU/KVM provisioner (see the module documentation).
pub struct QemuGuestProvisioner {
    options: QemuGuestOptions,
    /// The key each suspended guest's memory is sealed under, by VM
    /// directory. Held here only, never written anywhere: a provisioner of a
    /// restarted daemon has none, and cold-boots the guests it finds
    /// suspended.
    memory_keys: std::sync::Mutex<HashMap<PathBuf, SymmetricKey>>,
}

impl QemuGuestProvisioner {
    pub fn new(options: QemuGuestOptions) -> Self {
        Self {
            options,
            memory_keys: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn memory_keys(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, SymmetricKey>> {
        self.memory_keys.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether this provisioner holds the key of the guest in `guest_dir`'s
    /// sealed memory (a restarted daemon's does not).
    pub fn holds_memory_key(&self, guest_dir: &Path) -> bool {
        self.memory_keys().contains_key(guest_dir)
    }

    /// The options it was built with.
    pub fn options(&self) -> &QemuGuestOptions {
        &self.options
    }

    /// The VM directory of `session_id`'s guest.
    pub fn guest_dir(&self, session_id: &str) -> PathBuf {
        self.options.guests_dir.join(guest_name(session_id))
    }

    /// The image a starting point boots from: its own reference, or the
    /// configured image.
    fn image_for(&self, spec: &GuestSpec) -> Result<PathBuf, PullRpcError> {
        let reference = spec.starting_point.image.reference.trim();
        let image = if reference.is_empty() {
            self.options.image.clone().ok_or_else(|| {
                ah_executor_control_proto::guest::guest_runtime_unavailable(
                    "no guest image is configured ([enrollment.guest] image)",
                )
            })?
        } else {
            PathBuf::from(reference)
        };
        if !image.is_absolute() || !image.is_file() {
            return Err(ah_executor_control_proto::guest::guest_runtime_unavailable(
                format!(
                    "the guest image '{}' is not an existing file named by an absolute path",
                    image.display()
                ),
            ));
        }
        Ok(image)
    }

    /// Create the overlay on `image`.
    async fn create_overlay(
        &self,
        tools: &QemuTools,
        image: &Path,
        guest_dir: &Path,
    ) -> Result<(), String> {
        let info = run(tokio::process::Command::new(&tools.qemu_img)
            .args(["info", "--output=json", "--force-share"])
            .arg(image))
        .await?;
        let info: serde_json::Value = serde_json::from_slice(&info)
            .map_err(|error| format!("reading `qemu-img info`: {error}"))?;
        let format = info
            .get("format")
            .and_then(|value| value.as_str())
            .unwrap_or("qcow2")
            .to_string();
        let virtual_size = info.get("virtual-size").and_then(|value| value.as_u64()).unwrap_or(0);
        let mut command = tokio::process::Command::new(&tools.qemu_img);
        command
            .args(["create", "-q", "-f", "qcow2", "-F", &format, "-b"])
            .arg(image)
            .arg(guest_dir.join(DISK_FILE));
        if let Some(gb) = self.options.disk_gb {
            let wanted = gb.saturating_mul(1024 * 1024 * 1024);
            if wanted > virtual_size {
                command.arg(wanted.to_string());
            }
        }
        run(&mut command).await.map(|_| ())
    }

    /// Write the cloud-init seed ISO.
    async fn create_seed(
        &self,
        tools: &QemuTools,
        guest_dir: &Path,
        name: &str,
        keys: &GuestKeys,
    ) -> Result<(), String> {
        let host_key =
            keys.guest_host_key.as_ref().ok_or("the guest's host key was not generated")?;
        let host_private = std::fs::read_to_string(host_key)
            .map_err(|error| format!("reading the guest's host key: {error}"))?;
        let host_public = std::fs::read_to_string(format!("{}.pub", host_key.display()))
            .map_err(|error| format!("reading the guest's host key: {error}"))?;
        // Staged in the guest's private directory and removed once the ISO
        // is written; the ISO itself is removed with the guest.
        let staging = guest_dir.join("seed");
        create_private_dir(&staging)?;
        let user_data = staging.join("user-data");
        let meta_data = staging.join("meta-data");
        write_private(
            &user_data,
            cloud_init_user_data(
                &self.options.ssh_user,
                &keys.authorized_key,
                &host_private,
                &host_public,
            )
            .as_bytes(),
        )?;
        write_private(
            &meta_data,
            cloud_init_meta_data(name, &format!("{name}-{}", uuid::Uuid::new_v4())).as_bytes(),
        )?;
        let iso = guest_dir.join(SEED_FILE);
        let outcome = match &tools.seed {
            SeedTool::CloudLocalds(tool) => {
                run(tokio::process::Command::new(tool).arg(&iso).arg(&user_data).arg(&meta_data))
                    .await
            }
            SeedTool::Mkisofs(tool) => {
                run(tokio::process::Command::new(tool)
                    .args(["-quiet", "-output"])
                    .arg(&iso)
                    .args(["-volid", "cidata", "-joliet", "-rock"])
                    .arg(&user_data)
                    .arg(&meta_data))
                .await
            }
        };
        let _ = std::fs::remove_dir_all(&staging);
        outcome.map(|_| ())
    }

    /// Start `pasta` with QEMU inside its namespace, detached from the
    /// daemon (its own process group: a daemon restart re-adopts it).
    async fn launch(
        &self,
        tools: &QemuTools,
        guest_dir: &Path,
        name: &str,
        port: u16,
        incoming: bool,
    ) -> Result<(), String> {
        let log = std::fs::File::create(guest_dir.join(LAUNCH_LOG))
            .map_err(|error| format!("creating the launch log: {error}"))?;
        let log_err =
            log.try_clone().map_err(|error| format!("creating the launch log: {error}"))?;
        let launch = QemuLaunch {
            name,
            guest_dir,
            cpus: self.options.cpus,
            memory_mb: self.options.memory_mb,
            port,
            incoming,
        };
        let outbound = OutboundInterfaces::of_host().require()?;
        let dns = dns_mapping(
            &std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default(),
            std::fs::read_to_string("/run/systemd/resolve/resolv.conf").ok().as_deref(),
            self.options.dns_server,
            &host_local_addresses(),
            &outbound,
        );
        if dns.is_none() {
            warn!(
                component = "guest-sessions",
                "no DNS server is reachable through this host's outbound interface for the guest (set [enrollment.guest] dns-server); the guest resolves no names"
            );
        }
        let mut command = tokio::process::Command::new(&tools.pasta);
        command
            .args(pasta_args(port, &outbound, dns.as_ref()))
            .arg("--")
            .arg(&tools.qemu)
            .args(qemu_args(&launch))
            // Nothing of the daemon's environment (its credentials' paths,
            // its tokens) reaches the VM's processes.
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(log_err))
            .process_group(0)
            .kill_on_drop(false);
        let mut child = command.spawn().map_err(|error| format!("starting `pasta`: {error}"))?;
        if let Some(pid) = child.id() {
            write_private(&guest_dir.join(PASTA_PID_FILE), pid.to_string().as_bytes())?;
        }
        // Reap it whenever it exits, so it never lingers as a zombie, and
        // note how it ended beside what it printed.
        let log_path = guest_dir.join(LAUNCH_LOG);
        tokio::spawn(async move {
            if let Ok(status) = child.wait().await {
                use std::io::Write as _;
                if let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(&log_path) {
                    let _ = writeln!(log, "pasta exited: {status}");
                }
            }
        });
        Ok(())
    }

    /// Whether the guest's VM processes are running.
    fn vm_running(guest_dir: &Path) -> bool {
        guest_group(guest_dir).is_some()
            || read_pid(&guest_dir.join(QEMU_PID_FILE)).is_some_and(|pid| {
                process_alive(pid) && process_mentions(pid, &guest_dir.display().to_string())
            })
    }

    /// Wait until the guest's runner answers the handshake over its pinned
    /// SSH, or fail when its VM exits or `timeout` passes.
    async fn wait_until_answering(handle: &GuestHandle, timeout: Duration) -> Result<(), String> {
        let started = Instant::now();
        let transport = handle.transport();
        let mut missing = 0;
        loop {
            missing = if Self::vm_running(&handle.guest_dir) {
                0
            } else {
                missing + 1
            };
            if missing >= 3 {
                transport.close().await;
                return Err(format!(
                    "the guest's VM exited: {}",
                    tail(&handle.guest_dir.join(LAUNCH_LOG), 2048)
                ));
            }
            let last = match transport
                .call(
                    &GuestRequest::Hello {
                        protocol: GUEST_PROTOCOL_VERSION,
                    },
                    Duration::from_secs(30),
                )
                .await
            {
                Ok(GuestReply::Hello { .. }) => {
                    transport.close().await;
                    return Ok(());
                }
                Ok(other) => format!("{other:?}"),
                Err(error) => error.to_string(),
            };
            if started.elapsed() >= timeout {
                transport.close().await;
                return Err(format!(
                    "the guest did not answer over SSH within {} s (last: {last})",
                    timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// Apply the starting point's delta inside the guest (D10), over its
    /// pinned SSH: the guest's image holds the repository at the delta's
    /// ancestor; nothing is mounted from the host.
    async fn apply_delta(
        handle: &GuestHandle,
        workspace_path: &Path,
        delta: &ah_workspace_delta::WorkspaceDelta,
    ) -> Result<(), PullRpcError> {
        let delta = serde_json::to_value(delta).map_err(|error| {
            PullRpcError::internal(format!("encoding the starting-point delta: {error}"))
        })?;
        let transport = handle.transport();
        let reply = transport
            .call(
                &GuestRequest::ApplyStartingPoint {
                    workspace_path: workspace_path.display().to_string(),
                    delta,
                },
                super::transport::GUEST_CALL_TIMEOUT,
            )
            .await;
        transport.close().await;
        match reply.map_err(super::transport::GuestTransportError::into_pull_rpc_error)? {
            GuestReply::Ack => Ok(()),
            GuestReply::Refused(refused) => Err(refused),
            other => Err(PullRpcError::internal(format!(
                "the guest answered the starting-point delta with {other:?}"
            ))),
        }
    }

    /// Stop the guest's VM: QMP `quit`, then kill what is left of this
    /// guest's processes (checked against its directory before any signal).
    async fn stop_vm(guest_dir: &Path) {
        let socket = guest_dir.join(QMP_SOCKET);
        if socket.exists() {
            let quit = async {
                let mut qmp = Qmp::connect(&socket).await?;
                qmp.execute("quit", None).await
            };
            let _ = tokio::time::timeout(Duration::from_secs(5), quit).await;
        }
        // `quit` gets a moment; whatever is left of this guest's process
        // group (`pasta` and its QEMU) is killed.
        let started = Instant::now();
        let mut signalled = false;
        while let Some((pgid, _)) = guest_group(guest_dir) {
            if started.elapsed() > Duration::from_secs(10) {
                break;
            }
            if !signalled && started.elapsed() > Duration::from_secs(3) {
                kill_group(pgid);
                signalled = true;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// After an incoming migration the guest stays as it was saved (paused):
    /// wait until QEMU has loaded it, then let it run.
    async fn continue_after_incoming(guest_dir: &Path, timeout: Duration) -> Result<(), String> {
        let started = Instant::now();
        let socket = guest_dir.join(QMP_SOCKET);
        loop {
            if started.elapsed() > timeout {
                return Err("the guest's saved memory did not load in time".to_string());
            }
            if let Ok(mut qmp) = Qmp::connect(&socket).await {
                let status = qmp.execute("query-status", None).await?;
                match status.get("status").and_then(|value| value.as_str()) {
                    Some("running") => return Ok(()),
                    Some("inmigrate") | Some("prelaunch") | None => {}
                    Some(_) => {
                        qmp.execute("cont", None).await?;
                        return Ok(());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Save the stopped guest's memory to `state`, sealed under `key`: QEMU
    /// migrates into a pipe (`getfd`, `migrate fd:`) whose other end this
    /// daemon seals, so no plaintext of it reaches the disk.
    async fn save_memory(qmp: &mut Qmp, state: &Path, key: &SymmetricKey) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(state)
            .map_err(|error| format!("creating {}: {error}", state.display()))?;
        let (mut reader, writer) =
            std::io::pipe().map_err(|error| format!("creating the migration pipe: {error}"))?;
        let key = key.clone();
        let sealing = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            let mut sealed = SealedWriter::new(std::io::BufWriter::new(file), &key)?;
            std::io::copy(&mut reader, &mut sealed)?;
            let file = sealed.finish()?.into_inner().map_err(|error| error.into_error())?;
            file.sync_all()
        });
        let handed = qmp.send_fd(MIGRATION_FD_NAME, writer.as_fd()).await;
        // QEMU holds its own copy now (or none): the sealing thread sees the
        // end of the stream once QEMU closes it.
        drop(writer);
        let migrated = async {
            handed?;
            qmp.execute(
                "migrate",
                Some(json!({ "uri": format!("fd:{MIGRATION_FD_NAME}") })),
            )
            .await?;
            let started = Instant::now();
            loop {
                let status = qmp.execute("query-migrate", None).await?;
                match status.get("status").and_then(|value| value.as_str()) {
                    Some("completed") => return Ok(()),
                    Some("failed") | Some("cancelled") => {
                        return Err(format!("saving the guest's memory failed: {status}"));
                    }
                    _ => {}
                }
                if started.elapsed() > SUSPEND_TIMEOUT {
                    return Err("saving the guest's memory timed out".to_string());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        .await;
        if migrated.is_err() {
            // QEMU may still hold the pipe; closing it ends the sealing
            // thread (a VM that is stopped instead closes it too).
            let _ = qmp.execute("closefd", Some(json!({ "fdname": MIGRATION_FD_NAME }))).await;
        }
        let sealed = tokio::time::timeout(SUSPEND_TIMEOUT, sealing).await;
        migrated?;
        match sealed {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(error))) => Err(format!("sealing the guest's memory: {error}")),
            Ok(Err(error)) => Err(format!("sealing the guest's memory: {error}")),
            Err(_) => Err("sealing the guest's memory timed out".to_string()),
        }
    }

    /// Load `state`, sealed under `key`, into the guest's QEMU waiting for an
    /// incoming migration (`-incoming defer`): the daemon opens it into a
    /// pipe whose other end QEMU reads (`getfd`, `migrate-incoming fd:`),
    /// then lets the guest run.
    async fn load_memory(
        guest_dir: &Path,
        state: &Path,
        key: SymmetricKey,
        timeout: Duration,
    ) -> Result<(), String> {
        let socket = guest_dir.join(QMP_SOCKET);
        let started = Instant::now();
        let mut qmp = loop {
            match Qmp::connect(&socket).await {
                Ok(qmp) => break qmp,
                Err(error) if started.elapsed() > timeout => {
                    return Err(format!(
                        "QEMU did not come up to load the guest's memory: {error}"
                    ));
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        };
        let file = std::fs::File::open(state)
            .map_err(|error| format!("opening {}: {error}", state.display()))?;
        let (reader, writer) =
            std::io::pipe().map_err(|error| format!("creating the migration pipe: {error}"))?;
        qmp.send_fd(MIGRATION_FD_NAME, reader.as_fd()).await?;
        drop(reader);
        // A stream that does not open whole ends early, and QEMU fails the
        // incoming migration rather than run a damaged guest.
        let unsealing = tokio::task::spawn_blocking(move || {
            unseal(std::io::BufReader::new(file), &key, writer)
        });
        qmp.execute(
            "migrate-incoming",
            Some(json!({ "uri": format!("fd:{MIGRATION_FD_NAME}") })),
        )
        .await?;
        drop(qmp);
        match tokio::time::timeout(timeout, unsealing).await {
            Ok(Ok(Ok(_))) => {}
            Ok(Ok(Err(error))) => return Err(format!("opening the sealed memory: {error}")),
            Ok(Err(error)) => return Err(format!("opening the sealed memory: {error}")),
            Err(_) => return Err("loading the guest's memory timed out".to_string()),
        }
        Self::continue_after_incoming(guest_dir, timeout).await
    }

    /// Write `handle` (and fail the provision when it cannot be written).
    fn persist(handle: &GuestHandle) -> Result<(), PullRpcError> {
        persist_handle(handle).map_err(PullRpcError::internal)
    }

    /// The handle of a guest that does not answer yet (no port): enough for
    /// [`GuestProvisioner::teardown`] to destroy it.
    fn placeholder(session_id: &str, guest_dir: &Path, deadline_unix: i64) -> GuestHandle {
        let keys_dir = guest_dir.join("keys");
        GuestHandle {
            session_id: session_id.to_string(),
            guest_dir: guest_dir.to_path_buf(),
            deadline_unix,
            endpoint: GuestEndpoint::Ssh(SshEndpoint {
                host: "127.0.0.1".to_string(),
                port: 0,
                user: "root".to_string(),
                identity_file: keys_dir.join("id_ed25519"),
                known_hosts_file: keys_dir.join("known_hosts"),
                host_key_alias: guest_name(session_id),
                control_path: Some(guest_dir.join("cm.sock")),
                program: None,
                runner_dirs: None,
            }),
            suspended: false,
        }
    }

    /// The handle of a guest reached on `port`.
    fn handle_for(
        &self,
        spec_session: &str,
        guest_dir: &Path,
        keys: &GuestKeys,
        port: u16,
        deadline_unix: i64,
    ) -> GuestHandle {
        GuestHandle {
            session_id: spec_session.to_string(),
            guest_dir: guest_dir.to_path_buf(),
            deadline_unix,
            endpoint: GuestEndpoint::Ssh(SshEndpoint {
                host: "127.0.0.1".to_string(),
                port,
                user: self.options.ssh_user.clone(),
                identity_file: keys.identity_file.clone(),
                known_hosts_file: keys.known_hosts_file.clone(),
                host_key_alias: guest_name(spec_session),
                control_path: Some(guest_dir.join("cm.sock")),
                program: self.options.program.clone(),
                runner_dirs: self.options.runner_dirs.clone(),
            }),
            suspended: false,
        }
    }

    async fn provision_in(
        &self,
        tools: &QemuTools,
        spec: &GuestSpec,
        guest_dir: &Path,
    ) -> Result<GuestHandle, PullRpcError> {
        let name = guest_name(&spec.session_id);
        let image = self.image_for(spec)?;
        // On the books before anything is created in it: a daemon that dies
        // from here on finds this guest at its next start and destroys it.
        let mut handle = Self::placeholder(&spec.session_id, guest_dir, spec.deadline_unix);
        Self::persist(&handle)?;
        let keys_dir = guest_dir.join("keys");
        let mut keys = GuestKeys::mint(&keys_dir, &name).await.map_err(PullRpcError::internal)?;
        keys.pregenerate_host_key(&keys_dir, &name)
            .await
            .map_err(PullRpcError::internal)?;
        self.create_overlay(tools, &image, guest_dir).await.map_err(|error| {
            PullRpcError::internal(format!("creating the guest's disk: {error}"))
        })?;
        self.create_seed(tools, guest_dir, &name, &keys).await.map_err(|error| {
            PullRpcError::internal(format!("creating the guest's cloud-init seed: {error}"))
        })?;
        let port = free_loopback_port().map_err(PullRpcError::internal)?;
        handle = self.handle_for(&spec.session_id, guest_dir, &keys, port, spec.deadline_unix);
        Self::persist(&handle)?;
        self.launch(tools, guest_dir, &name, port, false)
            .await
            .map_err(PullRpcError::internal)?;
        Self::wait_until_answering(&handle, self.options.boot_timeout)
            .await
            .map_err(|error| PullRpcError::internal(format!("booting the guest: {error}")))?;
        if let Some(delta) = spec.starting_point.delta.as_ref() {
            Self::apply_delta(&handle, &spec.starting_point.workspace_path, delta).await?;
        }
        info!(
            component = "guest-sessions",
            session_id = %spec.session_id,
            port,
            "the session's guest booted"
        );
        Ok(handle)
    }
}

/// Run `command` to completion; its standard output, or why it failed.
async fn run(command: &mut tokio::process::Command) -> Result<Vec<u8>, String> {
    let program = command.as_std().get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|error| format!("running `{program}`: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "`{program}` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Write `bytes` to `path`, readable by its owner only.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("writing {}: {error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("writing {}: {error}", path.display()))
}

#[async_trait]
impl GuestProvisioner for QemuGuestProvisioner {
    /// Ready when `/dev/kvm` opens for reading and writing (D1: no emulated
    /// fallback), QEMU, `qemu-img`, `pasta` and a seed tool are on `PATH`,
    /// the image is configured and exists, and the guests' directory can be
    /// created with room for its sockets' paths.
    async fn probe(&self) -> Result<(), String> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .map_err(|error| format!("/dev/kvm is not usable: {error}"))?;
        resolve_tools()?;
        OutboundInterfaces::of_host().require()?;
        let image = self
            .options
            .image
            .as_ref()
            .ok_or("no guest image is configured ([enrollment.guest] image)")?;
        if !image.is_absolute() || !image.is_file() {
            return Err(format!(
                "the guest image '{}' is not an existing file named by an absolute path",
                image.display()
            ));
        }
        create_private_dir(&self.options.guests_dir)?;
        let longest = self.options.guests_dir.display().to_string().len()
            + "/ah-guest-".len()
            + BUDGETED_SESSION_ID_LEN
            + "/qmp.sock".len();
        if longest > MAX_SOCKET_PATH {
            return Err(format!(
                "the guests' directory '{}' is too long for a guest's sockets ({longest} > \
                 {MAX_SOCKET_PATH} bytes)",
                self.options.guests_dir.display()
            ));
        }
        Ok(())
    }

    async fn provision(&self, spec: &GuestSpec) -> Result<GuestHandle, PullRpcError> {
        if !is_safe_session_component(&spec.session_id) {
            return Err(PullRpcError::bad_request(format!(
                "session id '{}' cannot name a guest",
                spec.session_id
            )));
        }
        // The guest's QMP socket and SSH ControlMaster live in its VM
        // directory, and a Unix socket's path has a hard limit.
        let longest = self.guest_dir(&spec.session_id).join(QMP_SOCKET).display().to_string().len();
        if longest > MAX_SOCKET_PATH {
            return Err(PullRpcError::bad_request(format!(
                "session id '{}' is too long for its guest's sockets under '{}' ({longest} > \
                 {MAX_SOCKET_PATH} bytes)",
                spec.session_id,
                self.options.guests_dir.display()
            )));
        }
        let tools =
            resolve_tools().map_err(ah_executor_control_proto::guest::guest_runtime_unavailable)?;
        let guest_dir = self.guest_dir(&spec.session_id);
        if guest_dir.exists() {
            // Left by a launch that failed or a daemon that died: nothing
            // else owns it (the router serializes a session's launches).
            warn!(component = "guest-sessions", session_id = %spec.session_id, "destroying a stale guest directory before the launch");
            self.memory_keys().remove(&guest_dir);
            Self::stop_vm(&guest_dir).await;
            let _ = std::fs::remove_dir_all(&guest_dir);
        }
        create_private_dir(&self.options.guests_dir).map_err(PullRpcError::internal)?;
        create_private_dir(&guest_dir).map_err(PullRpcError::internal)?;
        match self.provision_in(&tools, spec, &guest_dir).await {
            Ok(handle) => Ok(handle),
            Err(error) => {
                Self::stop_vm(&guest_dir).await;
                let _ = std::fs::remove_dir_all(&guest_dir);
                Err(error)
            }
        }
    }

    async fn teardown(&self, handle: &GuestHandle) -> Result<(), String> {
        if let GuestEndpoint::Ssh(endpoint) = &handle.endpoint {
            endpoint.target().stop_control_master().await;
        }
        self.memory_keys().remove(&handle.guest_dir);
        Self::stop_vm(&handle.guest_dir).await;
        if Self::vm_running(&handle.guest_dir) {
            return Err(format!(
                "the guest of session '{}' is still running",
                handle.session_id
            ));
        }
        match std::fs::remove_dir_all(&handle.guest_dir) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("removing {}: {error}", handle.guest_dir.display())),
        }
    }

    /// The persisted guests, and a placeholder for every `ah-guest-*`
    /// directory without a handle (a launch that died before writing one), so
    /// the router's adopt-or-reap destroys it too.
    async fn list(&self) -> Vec<GuestHandle> {
        let mut handles = persisted_handles(&self.options.guests_dir);
        let Ok(entries) = std::fs::read_dir(&self.options.guests_dir) else {
            return handles;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Some(session) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("ah-guest-"))
                .map(str::to_string)
            else {
                continue;
            };
            if dir.is_dir()
                && !dir.join(super::provisioner::HANDLE_FILE).exists()
                && !handles.iter().any(|handle| handle.guest_dir == dir)
            {
                handles.push(Self::placeholder(&session, &dir, 0));
            }
        }
        handles
    }

    async fn suspend(&self, handle: &GuestHandle) -> Result<GuestHandle, String> {
        if let GuestEndpoint::Ssh(endpoint) = &handle.endpoint {
            endpoint.target().stop_control_master().await;
        }
        let state = handle.guest_dir.join(MEMORY_STATE_FILE);
        let _ = std::fs::remove_file(&state);
        let socket = handle.guest_dir.join(QMP_SOCKET);
        // A fresh key for every suspend, held only in this daemon's memory.
        let key = SymmetricKey::generate();
        let saved = async {
            let mut qmp = Qmp::connect(&socket).await?;
            qmp.execute("stop", None).await?;
            Self::save_memory(&mut qmp, &state, &key).await?;
            qmp.execute("quit", None).await.map(|_| ())
        };
        if let Err(error) = saved.await {
            // Keep it running as it was.
            if let Ok(mut qmp) = Qmp::connect(&socket).await {
                let _ = qmp.execute("cont", None).await;
            }
            let _ = std::fs::remove_file(&state);
            return Err(error);
        }
        Self::stop_vm(&handle.guest_dir).await;
        self.memory_keys().insert(handle.guest_dir.clone(), key);
        let mut suspended = handle.clone();
        suspended.suspended = true;
        persist_handle(&suspended)?;
        info!(component = "guest-sessions", session_id = %handle.session_id, "suspended the session's guest to disk");
        Ok(suspended)
    }

    async fn resume(&self, handle: &GuestHandle) -> Result<GuestHandle, PullRpcError> {
        let tools =
            resolve_tools().map_err(ah_executor_control_proto::guest::guest_runtime_unavailable)?;
        let dir = &handle.guest_dir;
        let name = guest_name(&handle.session_id);
        let state = dir.join(MEMORY_STATE_FILE);
        // Taken: a key opens its sealed memory once.
        let key = self.memory_keys().remove(dir);
        let mut resumed = handle.clone();
        resumed.suspended = false;
        let mut port = free_loopback_port().map_err(PullRpcError::internal)?;
        let mut loaded = false;
        match key {
            Some(key) if state.is_file() => {
                self.launch(&tools, dir, &name, port, true)
                    .await
                    .map_err(PullRpcError::internal)?;
                match Self::load_memory(dir, &state, key, self.options.boot_timeout).await {
                    Ok(()) => loaded = true,
                    Err(error) => {
                        warn!(component = "guest-sessions", session_id = %handle.session_id, %error, "the suspended guest's memory did not load; booting it again from its disk");
                        Self::stop_vm(dir).await;
                        port = free_loopback_port().map_err(PullRpcError::internal)?;
                    }
                }
            }
            _ => {
                info!(component = "guest-sessions", session_id = %handle.session_id, "this daemon holds no key to the suspended guest's memory (it restarted); booting the guest again from its disk");
            }
        }
        // What cannot be loaded is discarded, never kept for later.
        let _ = std::fs::remove_file(&state);
        if !loaded {
            self.launch(&tools, dir, &name, port, false)
                .await
                .map_err(PullRpcError::internal)?;
        }
        if let GuestEndpoint::Ssh(endpoint) = &mut resumed.endpoint {
            endpoint.port = port;
        }
        if let Err(error) = Self::wait_until_answering(&resumed, self.options.boot_timeout).await {
            Self::stop_vm(&handle.guest_dir).await;
            return Err(PullRpcError::internal(format!(
                "resuming the guest: {error}"
            )));
        }
        persist_handle(&resumed).map_err(PullRpcError::internal)?;
        info!(component = "guest-sessions", session_id = %handle.session_id, port, from_memory = loaded, "resumed the session's guest");
        Ok(resumed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D7: the guest's namespace forwards nothing out and only the SSH port
    /// in, from the host's loopback, and the gateway is not mapped to the
    /// host.
    #[test]
    fn pasta_isolates_the_guests_network() {
        let both = OutboundInterfaces {
            ipv4: Some("eth0".to_string()),
            ipv6: Some("eth1".to_string()),
        };
        let dns = DnsMapping {
            forward: "10.255.255.254".parse().unwrap(),
            host: "192.0.2.53".parse().unwrap(),
        };
        let args = pasta_args(40123, &both, Some(&dns));
        let joined = args.join(" ");
        assert!(joined.contains("--no-map-gw"), "{joined}");
        assert!(joined.contains("--tcp-ns none"), "{joined}");
        assert!(joined.contains("--udp-ns none"), "{joined}");
        assert!(joined.contains("--udp-ports none"), "{joined}");
        assert!(joined.ends_with("--tcp-ports 127.0.0.1/40123"), "{joined}");
        // What leaves the namespace leaves through the outbound interface.
        assert!(joined.contains("--outbound-if4 eth0"), "{joined}");
        assert!(joined.contains("--outbound-if6 eth1"), "{joined}");
        assert!(!joined.contains("-only"), "{joined}");
        assert!(
            joined.contains("--dns-forward 10.255.255.254 --dns-host 192.0.2.53"),
            "{joined}"
        );
        // A family without an outbound interface is off in the namespace.
        let v4 = OutboundInterfaces {
            ipv4: Some("eth0".to_string()),
            ipv6: None,
        };
        let joined = pasta_args(1, &v4, None).join(" ");
        assert!(
            joined.contains("--outbound-if4 eth0 --ipv4-only"),
            "{joined}"
        );
        assert!(!joined.contains("--dns-forward"), "{joined}");
        let v6 = OutboundInterfaces {
            ipv4: None,
            ipv6: Some("wg0".to_string()),
        };
        let joined = pasta_args(1, &v6, None).join(" ");
        assert!(
            joined.contains("--outbound-if6 wg0 --ipv6-only"),
            "{joined}"
        );
        // No default route at all: no guest.
        assert!(OutboundInterfaces::default().require().is_err());
    }

    /// The outbound interfaces come from the kernel's route tables: the
    /// default route with the lowest metric, never `lo`, a reject route or
    /// a down one.
    #[test]
    fn the_outbound_interface_is_the_default_routes() {
        let v4 = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                  eth0\t0000FEA9\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
                  wg0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                  eth0\t00000000\t01B01BAC\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                  down0\t00000000\t01B01BAC\t0002\t0\t0\t1\t00000000\t0\t0\t0\n";
        assert_eq!(default_route_interface_v4(v4).as_deref(), Some("eth0"));
        assert_eq!(default_route_interface_v4("Iface\tDestination\n"), None);
        let zeros = "00000000000000000000000000000000";
        let v6 = format!(
            "{zeros} 00 {zeros} 00 {zeros} ffffffff 00000001 00000000 00200200       lo\n\
             fe800000000000000000000000000000 40 {zeros} 00 {zeros} 00000100 00000001 00000000 \
             00000001     eth0\n\
             {zeros} 00 {zeros} 00 fe800000000000000000000000000001 00000400 00000001 00000000 \
             00000003     eth1\n"
        );
        assert_eq!(default_route_interface_v6(&v6).as_deref(), Some("eth1"));
        assert_eq!(default_route_interface_v6(""), None);
    }

    /// The guest's lookups go to a resolver reached through the outbound
    /// interface: the configured one, else the host's first resolver that is
    /// not one of its own addresses (here systemd-resolved's upstream behind
    /// a local stub); none when the host's first resolver is a loopback stub
    /// (it never leaves the namespace) or nothing reachable is known.
    #[test]
    fn the_guests_dns_goes_to_a_resolver_beyond_the_host() {
        let v4 = OutboundInterfaces {
            ipv4: Some("eth0".to_string()),
            ipv6: None,
        };
        let wsl = "# generated\nnameserver 10.255.255.254\nsearch example\n";
        let local: Vec<std::net::IpAddr> = vec![
            "127.0.0.1".parse().unwrap(),
            "10.255.255.254".parse().unwrap(),
            "172.17.0.1".parse().unwrap(),
        ];
        // A local proxy and nothing else: no mapping unless configured.
        assert_eq!(dns_mapping(wsl, None, None, &local, &v4), None);
        assert_eq!(
            dns_mapping(wsl, None, Some("1.1.1.1".parse().unwrap()), &local, &v4),
            Some(DnsMapping {
                forward: "10.255.255.254".parse().unwrap(),
                host: "1.1.1.1".parse().unwrap(),
            })
        );
        // A local proxy in front of upstreams systemd-resolved knows.
        let upstream = "nameserver 192.0.2.53\nnameserver 192.0.2.54\n";
        assert_eq!(
            dns_mapping(wsl, Some(upstream), None, &local, &v4).map(|dns| dns.host),
            Some("192.0.2.53".parse().unwrap())
        );
        // A plain upstream resolver maps to itself.
        assert_eq!(
            dns_mapping("nameserver 10.0.0.2\n", None, None, &local, &v4),
            Some(DnsMapping {
                forward: "10.0.0.2".parse().unwrap(),
                host: "10.0.0.2".parse().unwrap(),
            })
        );
        // A loopback stub never leaves the namespace.
        assert_eq!(
            dns_mapping("nameserver 127.0.0.53\n", Some(upstream), None, &local, &v4),
            None
        );
        // A family the namespace does not have is no use.
        assert_eq!(
            dns_mapping("nameserver 2001:db8::53\n", None, None, &local, &v4),
            None
        );
        assert_eq!(
            nameservers("nameserver fe80::1%eth0\nnameserver x\nsearch a\n"),
            vec!["fe80::1".parse::<std::net::IpAddr>().unwrap()]
        );
    }

    /// No shared filesystem, no console, only the SSH forward.
    #[test]
    fn qemu_shares_nothing_with_the_host() {
        let dir = Path::new("/var/lib/ah/guests/ah-guest-s1");
        let args = qemu_args(&QemuLaunch {
            name: "ah-guest-s1",
            guest_dir: dir,
            cpus: 2,
            memory_mb: 2048,
            port: 40123,
            incoming: false,
        });
        let joined = args.join(" ");
        for forbidden in [
            "-virtfs",
            "virtio-9p",
            "vhost-user-fs",
            "-chardev",
            "file:",
            "guestfwd",
        ] {
            assert!(!joined.contains(forbidden), "{forbidden} in {joined}");
        }
        assert!(joined.contains("-nodefaults"), "{joined}");
        assert!(joined.contains("-serial none"), "{joined}");
        assert!(joined.contains("accel=kvm"), "{joined}");
        assert!(joined.contains("hostfwd=tcp::40123-:22"), "{joined}");
        assert_eq!(joined.matches("hostfwd").count(), 1, "{joined}");
        let resumed = qemu_args(&QemuLaunch {
            incoming: true,
            ..QemuLaunch {
                name: "ah-guest-s1",
                guest_dir: dir,
                cpus: 2,
                memory_mb: 2048,
                port: 40124,
                incoming: false,
            }
        });
        // The saved memory is sealed on disk: QEMU waits for it on a pipe,
        // never reads a file.
        assert!(
            resumed.join(" ").ends_with("-incoming defer"),
            "{resumed:?}"
        );
        assert!(!resumed.join(" ").contains("memory"), "{resumed:?}");
    }

    /// The seed pins the pre-generated host key, generates none, and
    /// authorizes exactly the host's key; JSON keeps a hostile value inside
    /// its string.
    #[test]
    fn the_seed_carries_the_pinned_host_key() {
        let data = cloud_init_user_data(
            "root",
            "ssh-ed25519 AAAAhost host\n",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n",
            "ssh-ed25519 AAAAguest ah-guest-s1\n",
        );
        assert!(data.starts_with("#cloud-config\n"));
        let parsed: serde_json::Value =
            serde_json::from_str(data.trim_start_matches("#cloud-config\n")).expect("json");
        assert_eq!(parsed["ssh_deletekeys"], json!(true));
        assert_eq!(parsed["ssh_genkeytypes"], json!([]));
        assert_eq!(
            parsed["ssh_keys"]["ed25519_public"],
            json!("ssh-ed25519 AAAAguest ah-guest-s1")
        );
        assert_eq!(
            parsed["ssh_authorized_keys"],
            json!(["ssh-ed25519 AAAAhost host"])
        );
        assert_eq!(parsed["disable_root"], json!(false));
        let user = cloud_init_user_data("ah", "k\"\n- evil", "p", "q");
        let parsed: serde_json::Value =
            serde_json::from_str(user.trim_start_matches("#cloud-config\n")).expect("json");
        assert_eq!(
            parsed["users"][0]["ssh_authorized_keys"],
            json!(["k\"\n- evil"])
        );
        assert_eq!(parsed["disable_root"], json!(true));
        assert!(parsed.get("ssh_authorized_keys").is_none());
    }
}
