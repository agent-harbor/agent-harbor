// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox Profiles SBP-M4: backend admission and the Linux `local` lowering,
//! measured end to end (`specs/Sandboxing/Sandbox-Spec.md` § "Backend
//! admission"; `milestones/2026-09-29-Sandbox-Profiles.milestones.org`).
//!
//! [`e2e_linux_local_spec_fields_enforced_inside_sandbox`] runs one probe per
//! admitted field inside the real Linux `local` sandbox (sandbox-core: user,
//! mount, PID and network namespaces with the caller's own identity mapped,
//! as `ah sandbox` and `ah agent start` build it), configured from nothing
//! but the spec's admitted lowering (`ah_sandbox::linux_local`), and the same
//! probe unconfined as the control. Each control observes the opposite
//! outcome, so a row passes only when the sandbox made the difference:
//!
//! - `network = none`: the probe's request to a listener the test owns (on a
//!   non-loopback host address) delivers no byte; the control's does.
//! - `network = allowlist` (a host name and an address range): the
//!   allowlisted listener receives the probe's requests, by address and by
//!   name; a second listener, outside the allowlist, receives no byte from
//!   the probe and does from the control.
//! - `network = allowlist` with an address range alone (no host pattern),
//!   which takes the static egress chain without the filtering resolver: the
//!   listener inside the range receives the probe's request, one outside it
//!   receives no byte; the control's requests arrive at both.
//! - `network = allowlist` that admits nothing (no host pattern, no address
//!   range): neither listener receives a byte (sandbox-core installs its
//!   egress firewall only for a non-empty list, so this row guards against
//!   an unrestricted uplink); the control's requests arrive at both.
//! - `network = brokered`: no byte reaches the listener while nothing is
//!   granted; after the test, standing in for the session's egress broker,
//!   grants the listener's name over the resolver control channel, the
//!   probe's request arrives. The control reaches it directly.
//! - `host_view = full | system | none`: a file outside the workspace and
//!   outside the system view, and `/etc`, are visible as the view says (full:
//!   both; system: `/etc` only; none: neither); the control sees both.
//! - `limits` (pids, memory, cpu): with `pids.max` the probe forks fewer
//!   processes than it asks for, with `memory.max` a process that fills more
//!   memory is killed, and with `cpu.max` a second of busy work gets a tenth
//!   of the CPU; the control forks them all, keeps its memory and gets the
//!   whole second. These run in a delegated cgroup: the test re-runs itself
//!   under `systemd-run --user --scope -p Delegate=yes`, as `ah` relaunches
//!   itself into its delegated scope.
//!
//! [`e2e_backend_refuses_unmeasured_field`] admits a `devcontainer` spec
//! with an egress allowlist (an unmeasured cell): it is refused naming
//! `network`, and nothing was started (no child process of the test, no new
//! container in the host's container runtime). The same spec without the
//! allowlist is admitted.
//!
//! The hosts this runs on have user namespaces, cgroup v2 with a user
//! delegation, `slirp4netns`, `nft`, `curl`, `python3`, `systemd-run` and two
//! non-loopback IPv4 addresses. A host without one of them fails the test
//! naming what is missing; nothing is skipped.
//!
//! **Mocks, and why.** The listeners are plain TCP servers that count the
//! bytes they receive: the egress question is whether bytes arrive. The DNS
//! upstream is a stub bound to a host address (`ProcessConfig::dns_upstream`,
//! the hermetic-test knob sandbox-core documents), because the allowlisted
//! and granted names must resolve to the test's listeners without the public
//! internet. The broker's grant is sent with the production grant sink
//! (`ah_egress_broker::ControlSocketGrantSink`) without the approval dialog,
//! which `sandbox-core`'s `verify_agent_domain_request_grants_egress`
//! measures; what this row measures is that the brokered lowering opens
//! nothing but what the broker grants. Everything else is real: the
//! resolver, the spec, its admission and lowering, the sandbox, its
//! filesystem view, slirp4netns, nftables and the cgroup.

#![cfg(target_os = "linux")]

#[path = "../../sandbox-core/tests/support/scratch_user_env.rs"]
mod scratch_user_env;

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::os::unix::io::IntoRawFd as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_domain_types::sandbox::SandboxSpec;
use ah_egress_broker::EgressGrantSink as _;
use ah_process_output::ReliableOutput as _;
use ah_sandbox::linux_local::LinuxLocalLowering;
use ah_sandbox::spec_admission::{Admitted, LinuxHostAdmission, admit_on_linux_host};
use serde_json::{Value, json};

/// Set in the child this test runs in a delegated cgroup scope.
const SCOPE_CHILD_ENV: &str = "AH_SBP_M4_LIMITS_SCOPE_CHILD";
/// The file the scope child writes its observations to.
const SCOPE_RESULT_ENV: &str = "AH_SBP_M4_LIMITS_RESULT";
const THIS_TEST: &str = "e2e_linux_local_spec_fields_enforced_inside_sandbox";

const PIDS_MAX: u32 = 24;
const PIDS_ASKED: usize = 64;
const MEMORY_MAX: u64 = 64 * 1024 * 1024;
const CPU_QUOTA: (u64, u64) = (10_000, 100_000);

// ---------------------------------------------------------------------------
// The spec and its lowering
// ---------------------------------------------------------------------------

/// A `local` spec as the built-in resolves it, with `edit` applied to its
/// JSON form.
fn local_spec(edit: impl FnOnce(&mut Value)) -> SandboxSpec {
    let mut doc = json!({
        "schema_version": 1,
        "origin": { "profile": "sbp-m4", "revision": format!("sha256:{}", "cd".repeat(32)) },
        "backend": { "kind": "local" },
        "filesystem": {
            "access": "static",
            "host_view": "full",
            "rw_paths": [],
            "overlay_paths": [],
            "hidden_paths": [],
            "tmpfs_size": 67108864u64,
        },
        "network": { "mode": "none" },
        "nesting": { "containers": false, "vms": false, "kvm": false },
        "process": { "debug": false, "mmap_exec": { "policy": "allow", "allowlist": [] } },
        "escape": "denied",
        "limits": { "io_max": [] },
    });
    edit(&mut doc);
    SandboxSpec::from_json_value(&doc).unwrap_or_else(|e| panic!("{e}: {doc}"))
}

/// The Linux `local` backend's admission of `spec`, and its lowering. The
/// defaults admission compares with are [`local_spec`] unedited: every test
/// here edits only fields whose cell is ✓ (`network`, `host_view`, `limits`),
/// which are admitted whatever their default.
fn lower(spec: &SandboxSpec) -> LinuxLocalLowering {
    let admission = LinuxHostAdmission {
        defaults: Some(local_spec(|_| {})),
        ..LinuxHostAdmission::default()
    };
    match admit_on_linux_host(spec, &admission) {
        Ok(Admitted::LinuxLocal(lowering)) => *lowering,
        other => panic!("the local backend must admit and lower the spec: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Running a probe, confined and not
// ---------------------------------------------------------------------------

/// What a confined run needs beside the lowering.
#[derive(Default)]
struct Launch {
    /// The hermetic DNS upstream of the filtering resolver.
    dns_upstream: Option<std::net::SocketAddr>,
    /// The egress broker's resolver control channel (the resolver's end).
    broker_channel: Option<i32>,
    /// The delegated cgroup root, for the limits.
    cgroup_root: Option<PathBuf>,
}

/// Run `script` (`/bin/sh -c`) in the Linux `local` sandbox the lowering
/// describes, with `workspace` as its working directory, as the launch paths
/// build it: the host view's hidden entries, the egress settings and
/// address ranges, the cgroup limits.
fn run_confined(
    lowering: &LinuxLocalLowering,
    workspace: &Path,
    script: &str,
    launch: Launch,
) -> std::process::ExitStatus {
    // SAFETY: getuid(2) and getgid(2) cannot fail and touch no memory.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let namespaces = sandbox_core::NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let egress = lowering.egress(launch.broker_channel.is_some()).expect("egress settings");
    let hidden = lowering
        .host_view_hidden_paths(&[workspace.to_path_buf()])
        .expect("the host view's hidden entries");
    let workspace_text = workspace.to_string_lossy().into_owned();
    let filesystem = sandbox_core::FilesystemConfig {
        static_mode: lowering.static_mode,
        blacklist_paths: Vec::new(),
        working_dir: Some(workspace_text.clone()),
        bind_mounts: vec![(workspace_text.clone(), workspace_text.clone())],
        hidden_paths: hidden.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
        ..sandbox_core::FilesystemConfig::default()
    };
    let process = sandbox_core::ProcessConfig {
        command: vec!["/bin/sh".into(), "-c".into(), script.into()],
        working_dir: Some(workspace_text),
        env: vec![
            ("PATH".into(), std::env::var("PATH").expect("PATH")),
            ("WS".into(), workspace.to_string_lossy().into_owned()),
        ],
        tmpfs_size: Some(lowering.tmpfs_size_bytes.to_string()),
        net_isolation: true,
        allow_internet: egress.allow_internet,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: lowering.containers,
        init_files: Vec::new(),
        egress_allowlist_ips: Vec::new(),
        egress_allowlist_hosts: egress.hosts.clone(),
        dns_upstream: launch.dns_upstream,
        dns_min_ttl_secs: Some(30),
        resolver_control_fd: launch.broker_channel,
    };
    let mut sandbox = sandbox_core::Sandbox::with_namespace_config(namespaces)
        .with_filesystem(filesystem)
        .with_process_config(process)
        .with_egress_allowlist_networks(egress.networks.clone())
        .dying_with_launcher();
    if let Some(root) = launch.cgroup_root {
        sandbox = sandbox.with_cgroups(lowering.cgroup_config(root));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime
        .block_on(sandbox.exec_process_status())
        .expect("the sandbox ran the probe")
}

/// Run `script` on the host, unconfined: the control.
fn run_unconfined(workspace: &Path, script: &str) -> std::process::ExitStatus {
    Command::new("/bin/sh")
        .args(["-c", script])
        .current_dir(workspace)
        .env("WS", workspace)
        .status()
        .expect("the control ran")
}

fn read(workspace: &Path, name: &str) -> String {
    std::fs::read_to_string(workspace.join(name))
        .unwrap_or_else(|e| panic!("{name} was not written: {e}"))
        .trim()
        .to_string()
}

/// A fresh workspace (not under `/tmp`, which the sandbox replaces).
fn workspace() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("workspace")
}

// ---------------------------------------------------------------------------
// Listeners and the DNS upstream
// ---------------------------------------------------------------------------

/// A listener the test owns: it counts every byte it receives.
struct Listener {
    ip: Ipv4Addr,
    port: u16,
    bytes: Arc<AtomicUsize>,
}

impl Listener {
    fn bind(ip: Ipv4Addr) -> Self {
        let listener = TcpListener::bind((ip, 0)).unwrap_or_else(|e| panic!("bind {ip}: {e}"));
        let port = listener.local_addr().expect("address").port();
        let bytes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&bytes);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let counted = Arc::clone(&counted);
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 2048];
                    if let Ok(n) = stream.read(&mut buf) {
                        counted.fetch_add(n, Ordering::SeqCst);
                    }
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    );
                });
            }
        });
        Self { ip, port, bytes }
    }

    fn url(&self) -> String {
        format!("http://{}:{}/", self.ip, self.port)
    }

    fn url_named(&self, name: &str) -> String {
        format!("http://{name}:{}/", self.port)
    }

    fn received(&self) -> usize {
        self.bytes.load(Ordering::SeqCst)
    }
}

/// A DNS upstream on a host address answering `names` (A records) and
/// NXDOMAIN for every other name.
fn spawn_dns_upstream(ip: Ipv4Addr, names: BTreeMap<&'static str, Ipv4Addr>) -> u16 {
    let socket = UdpSocket::bind((ip, 0)).expect("bind the DNS upstream");
    let port = socket.local_addr().expect("address").port();
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        loop {
            let Ok((n, peer)) = socket.recv_from(&mut buf) else {
                continue;
            };
            let query = &buf[..n];
            let Some((name, qtype, qend)) = parse_query(query) else {
                continue;
            };
            let response = match (qtype, names.get(name.trim_end_matches('.'))) {
                (1, Some(ip)) => {
                    let mut answer = vec![0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4];
                    answer.extend_from_slice(&ip.octets());
                    respond(query, qend, [0x81, 0x80], 1, &answer)
                }
                (_, Some(_)) => respond(query, qend, [0x81, 0x80], 0, &[]),
                (_, None) => respond(query, qend, [0x81, 0x83], 0, &[]),
            };
            let _ = socket.send_to(&response, peer);
        }
    });
    port
}

/// The question of a DNS query (RFC 1035 §4.1.2): its name, type, and where
/// it ends.
fn parse_query(msg: &[u8]) -> Option<(String, u16, usize)> {
    let mut pos = 12usize;
    let mut labels = Vec::new();
    loop {
        let len = *msg.get(pos)? as usize;
        if len == 0 {
            pos += 1;
            break;
        }
        if len & 0xc0 != 0 {
            return None;
        }
        labels.push(String::from_utf8_lossy(msg.get(pos + 1..pos + 1 + len)?).into_owned());
        pos += 1 + len;
    }
    let qtype = u16::from_be_bytes([*msg.get(pos)?, *msg.get(pos + 1)?]);
    Some((labels.join(".").to_ascii_lowercase(), qtype, pos + 4))
}

/// The query's header and question with `flags` and `answers` (RFC 1035 §4.1.1).
fn respond(query: &[u8], qend: usize, flags: [u8; 2], ancount: u16, answers: &[u8]) -> Vec<u8> {
    let mut response = query[..qend].to_vec();
    response[2..4].copy_from_slice(&flags);
    response[6..8].copy_from_slice(&ancount.to_be_bytes());
    response[8..12].copy_from_slice(&[0, 0, 0, 0]);
    response.extend_from_slice(answers);
    response
}

/// Two distinct non-loopback IPv4 addresses of this host
/// (`ip -4 -o addr show`): slirp4netns does not forward a sandbox's
/// connection to the host's loopback, so the listeners bind to these.
fn host_addresses() -> (Ipv4Addr, Ipv4Addr) {
    let output = Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .reliable_output()
        .expect("ip");
    let mut found: Vec<Ipv4Addr> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut words = line.split_whitespace();
        while let Some(word) = words.next() {
            if word == "inet" {
                let addr = words.next().and_then(|cidr| cidr.split('/').next());
                if let Some(ip) = addr.and_then(|a| a.parse::<Ipv4Addr>().ok()) {
                    if !ip.is_loopback() && !found.contains(&ip) {
                        found.push(ip);
                    }
                }
            }
        }
    }
    assert!(
        found.len() >= 2,
        "this test needs two non-loopback IPv4 addresses on the host, found {found:?}"
    );
    (found[0], found[1])
}

/// The absolute path of `program` on `PATH`, resolved through its links (the
/// probe names it so the sandbox's `PATH` does not matter).
fn tool(program: &str) -> String {
    let output = Command::new("sh")
        .args(["-c", &format!("command -v {program}")])
        .reliable_output()
        .expect("sh");
    let found = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(
        output.status.success() && !found.is_empty(),
        "this test needs `{program}` on PATH"
    );
    std::fs::canonicalize(&found)
        .unwrap_or_else(|e| panic!("{found}: {e}"))
        .to_string_lossy()
        .into_owned()
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

type Row = Result<(), String>;

fn check(condition: bool, what: impl FnOnce() -> String) -> Row {
    if condition { Ok(()) } else { Err(what()) }
}

/// `curl` of `url`: the shell snippet appending `ok` or `refused` to `file`.
fn fetch(curl: &str, url: &str, file: &str) -> String {
    format!(
        "if {curl} -s -o /dev/null --connect-timeout 3 --max-time 5 '{url}'; then echo ok >> \"$WS/{file}\"; else echo refused >> \"$WS/{file}\"; fi; "
    )
}

fn network_none_row(curl: &str, target: &Listener) -> Row {
    let spec = local_spec(|_| {});
    let lowering = lower(&spec);
    let ws = workspace();
    let script = fetch(curl, &target.url(), "none.out");
    let before = target.received();
    run_confined(&lowering, ws.path(), &script, Launch::default());
    let confined = target.received() - before;
    check(confined == 0, || {
        format!("network none: {confined} bytes left the sandbox")
    })?;
    check(read(ws.path(), "none.out") == "refused", || {
        "network none: the probe connected".into()
    })?;
    let before = target.received();
    run_unconfined(ws.path(), &script);
    let control = target.received() - before;
    check(control > 0, || {
        "network none: the control delivered no byte (vacuous)".into()
    })
}

fn network_allowlist_row(curl: &str, allowed: &Listener, denied: &Listener, dns: u16) -> Row {
    let spec = local_spec(|doc| {
        doc["network"] = json!({
            "mode": "allowlist",
            "hosts": ["allowed.test"],
            "cidrs": [format!("{}/32", allowed.ip)],
        });
    });
    let lowering = lower(&spec);
    let ws = workspace();
    let script = [
        fetch(curl, &allowed.url(), "by-address.out"),
        fetch(curl, &allowed.url_named("allowed.test"), "by-name.out"),
        fetch(curl, &denied.url(), "denied.out"),
        fetch(curl, &denied.url_named("denied.test"), "denied-name.out"),
    ]
    .concat();
    let (allowed_before, denied_before) = (allowed.received(), denied.received());
    run_confined(
        &lowering,
        ws.path(),
        &script,
        Launch {
            dns_upstream: Some((allowed.ip, dns).into()),
            ..Launch::default()
        },
    );
    let reached = allowed.received() - allowed_before;
    let leaked = denied.received() - denied_before;
    check(read(ws.path(), "by-address.out") == "ok", || {
        "allowlist: the allowlisted address range was not reachable".into()
    })?;
    check(read(ws.path(), "by-name.out") == "ok", || {
        "allowlist: the allowlisted host name was not reachable".into()
    })?;
    check(reached > 0, || {
        "allowlist: the allowlisted listener received nothing".into()
    })?;
    check(leaked == 0, || {
        format!("allowlist: {leaked} bytes reached a listener outside it")
    })?;
    let before = denied.received();
    run_unconfined(ws.path(), &fetch(curl, &denied.url(), "control.out"));
    check(denied.received() > before, || {
        "allowlist: the control delivered no byte to the denied listener (vacuous)".into()
    })
}

/// An allowlist of an address range alone (no host pattern): the static
/// egress chain, with no filtering resolver. The listener inside the range
/// receives the probe's request; the one outside it receives no byte; the
/// control's requests arrive at both.
fn network_cidr_only_row(curl: &str, inside: &Listener, outside: &Listener) -> Row {
    let spec = local_spec(|doc| {
        doc["network"] = json!({
            "mode": "allowlist",
            "hosts": [],
            "cidrs": [format!("{}/32", inside.ip)],
        });
    });
    let lowering = lower(&spec);
    let egress = lowering.egress(false).map_err(|e| format!("cidr-only: {e}"))?;
    check(
        egress.allow_internet && egress.hosts.is_empty() && egress.networks.len() == 1,
        || {
            format!(
                "cidr-only: the lowering is not an uplink with one range and no host: {egress:?}"
            )
        },
    )?;
    let ws = workspace();
    let script = [
        fetch(curl, &inside.url(), "inside.out"),
        fetch(curl, &outside.url(), "outside.out"),
    ]
    .concat();
    let (inside_before, outside_before) = (inside.received(), outside.received());
    run_confined(&lowering, ws.path(), &script, Launch::default());
    let reached = inside.received() - inside_before;
    let leaked = outside.received() - outside_before;
    check(read(ws.path(), "inside.out") == "ok" && reached > 0, || {
        format!("cidr-only: the listener inside the range received {reached} bytes")
    })?;
    check(
        read(ws.path(), "outside.out") == "refused" && leaked == 0,
        || format!("cidr-only: {leaked} bytes reached the listener outside the range"),
    )?;
    let control = workspace();
    let (inside_before, outside_before) = (inside.received(), outside.received());
    run_unconfined(control.path(), &script);
    check(
        inside.received() > inside_before && outside.received() > outside_before,
        || "cidr-only: the control did not reach both listeners (vacuous)".into(),
    )
}

/// An allowlist that admits nothing: no uplink, so neither listener receives
/// a byte; the control's requests arrive at both.
fn network_empty_allowlist_row(curl: &str, first: &Listener, second: &Listener) -> Row {
    let spec = local_spec(|doc| {
        doc["network"] = json!({ "mode": "allowlist", "hosts": [], "cidrs": [] });
    });
    let lowering = lower(&spec);
    let ws = workspace();
    let script = [
        fetch(curl, &first.url(), "first.out"),
        fetch(curl, &second.url(), "second.out"),
    ]
    .concat();
    let (first_before, second_before) = (first.received(), second.received());
    run_confined(&lowering, ws.path(), &script, Launch::default());
    let leaked = (first.received() - first_before) + (second.received() - second_before);
    check(leaked == 0, || {
        format!("empty allowlist: {leaked} bytes left the sandbox")
    })?;
    check(
        read(ws.path(), "first.out") == "refused" && read(ws.path(), "second.out") == "refused",
        || "empty allowlist: a probe connected".into(),
    )?;
    let control = workspace();
    let (first_before, second_before) = (first.received(), second.received());
    run_unconfined(control.path(), &script);
    check(
        first.received() > first_before && second.received() > second_before,
        || "empty allowlist: the control did not reach both listeners (vacuous)".into(),
    )
}

fn network_brokered_row(curl: &str, target: &Listener, dns: u16) -> Row {
    let spec = local_spec(|doc| doc["network"] = json!({ "mode": "brokered" }));
    let lowering = lower(&spec);
    let ws = workspace();
    let (broker_end, resolver_end) = UnixStream::pair().expect("control channel");
    let script = format!(
        "{}{}touch \"$WS/denied-phase-done\"; i=0; while [ $i -lt 60 ]; do \
         if {curl} -s -o /dev/null --connect-timeout 2 --max-time 4 '{}'; then echo ok > \"$WS/granted.out\"; break; fi; \
         i=$((i+1)); sleep 0.5; done",
        fetch(curl, &target.url(), "direct.out"),
        fetch(curl, &target.url_named("granted.test"), "before-grant.out"),
        target.url_named("granted.test"),
    );
    let before = target.received();
    let at_grant = Arc::new(AtomicUsize::new(usize::MAX));
    let broker = {
        let marker = ws.path().join("denied-phase-done");
        let target_bytes = Arc::clone(&target.bytes);
        let at_grant = Arc::clone(&at_grant);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !marker.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            at_grant.store(target_bytes.load(Ordering::SeqCst), Ordering::SeqCst);
            ah_egress_broker::ControlSocketGrantSink::new(broker_end)
                .grant("granted.test")
                .map_err(|e| e.to_string())
        })
    };
    run_confined(
        &lowering,
        ws.path(),
        &script,
        Launch {
            dns_upstream: Some((target.ip, dns).into()),
            broker_channel: Some(resolver_end.into_raw_fd()),
            ..Launch::default()
        },
    );
    let grant = broker.join().expect("broker thread");
    let before_grant = at_grant.load(Ordering::SeqCst).saturating_sub(before);
    check(grant.is_ok(), || {
        format!("brokered: the grant was not applied: {grant:?}")
    })?;
    check(before_grant == 0, || {
        format!("brokered: {before_grant} bytes left the sandbox before anything was granted")
    })?;
    check(read(ws.path(), "direct.out") == "refused", || {
        "brokered: a direct connection left the sandbox".into()
    })?;
    check(read(ws.path(), "before-grant.out") == "refused", || {
        "brokered: an ungranted name was reachable".into()
    })?;
    check(read(ws.path(), "granted.out") == "ok", || {
        "brokered: the granted name never became reachable".into()
    })?;
    check(target.received() > before, || {
        "brokered: the granted request never arrived".into()
    })?;
    let before = target.received();
    run_unconfined(ws.path(), &fetch(curl, &target.url(), "control.out"));
    check(target.received() > before, || {
        "brokered: the control delivered no byte (vacuous)".into()
    })
}

/// The host view rows: `full`, `system` and `none` each see a file outside
/// the workspace and outside the system view (`marker`) and `/etc` as the
/// view says; the control sees both.
fn host_view_rows(marker: &Path) -> Vec<(String, Row)> {
    let script = format!(
        "if [ -e '{}' ]; then echo visible; else echo hidden; fi > \"$WS/marker.out\"; \
         if [ -e /etc/passwd ]; then echo visible; else echo hidden; fi > \"$WS/etc.out\"",
        marker.display()
    );
    let mut rows = Vec::new();
    for (view, marker_seen, etc_seen) in [
        ("full", "visible", "visible"),
        ("system", "hidden", "visible"),
        ("none", "hidden", "hidden"),
    ] {
        let spec = local_spec(|doc| doc["filesystem"]["host_view"] = json!(view));
        let lowering = lower(&spec);
        let ws = workspace();
        let status = run_confined(&lowering, ws.path(), &script, Launch::default());
        let row = (|| {
            check(status.success(), || {
                format!("host view {view}: the probe failed: {status}")
            })?;
            let (seen_marker, seen_etc) =
                (read(ws.path(), "marker.out"), read(ws.path(), "etc.out"));
            check(seen_marker == marker_seen && seen_etc == etc_seen, || {
                format!(
                    "host view {view}: the probe saw the outside file {seen_marker} and /etc \
                     {seen_etc}; the view hides {}",
                    if view == "full" {
                        "neither"
                    } else if view == "system" {
                        "the file"
                    } else {
                        "both"
                    }
                )
            })?;
            let control = workspace();
            run_unconfined(control.path(), &script);
            check(
                read(control.path(), "marker.out") == "visible"
                    && read(control.path(), "etc.out") == "visible",
                || format!("host view {view}: the control did not see both (vacuous)"),
            )
        })();
        rows.push((format!("host_view {view}"), row));
    }
    rows
}

/// The limits probe: forks `PIDS_ASKED` sleepers, counts those that started
/// and reaps them; fills twice `memory.max` in one process; burns a second of wall
/// time and reports the CPU time it got.
fn limits_script(python: &str) -> String {
    format!(
        "{python} -c 'import os,time\nn=0\nfor i in range({PIDS_ASKED}):\n  try:\n    pid=os.fork()\n  except OSError:\n    break\n  if pid==0:\n    time.sleep(1); os._exit(0)\n  n+=1\nprint(n, flush=True)\nfor _ in range(n):\n  os.wait()' > \"$WS/pids.out\"; \
         if {python} -c 'b=bytearray({fill}); b[::4096]=b\"x\"*len(b[::4096]); print(len(b))' > /dev/null 2>&1; then echo kept; else echo killed; fi > \"$WS/memory.out\"; \
         {python} -c 'import time,os\nend=time.monotonic()+1.0\nwhile time.monotonic()<end: pass\nt=os.times()\nprint(t.user+t.system)' > \"$WS/cpu.out\"",
        fill = 2 * MEMORY_MAX
    )
}

/// The limits row's confined half, in this test's delegated scope (the
/// child): writes `pids memory cpu` to the result file.
fn limits_in_delegated_scope() {
    let result = PathBuf::from(std::env::var_os(SCOPE_RESULT_ENV).expect("result file"));
    let own = std::fs::read_to_string("/proc/self/cgroup").expect("own cgroup");
    let scope = own
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|path| PathBuf::from(format!("/sys/fs/cgroup{path}")))
        .expect("a cgroup v2 path");
    // The scope may hold no process of its own once it has children
    // ("no internal processes"), so this process moves into a leaf, as `ah`
    // moves itself into its `ah-supervisor` leaf.
    let leaf = scope.join("probe-supervisor");
    std::fs::create_dir_all(&leaf).expect("supervisor leaf");
    std::fs::write(leaf.join("cgroup.procs"), std::process::id().to_string())
        .expect("move into the leaf");
    let spec = local_spec(|doc| {
        doc["limits"] = json!({
            "pids_max": PIDS_MAX,
            "memory_max": MEMORY_MAX,
            "cpu_max": { "quota_us": CPU_QUOTA.0, "period_us": CPU_QUOTA.1 },
            "io_max": [],
        });
    });
    let lowering = lower(&spec);
    let ws = workspace();
    let python = tool("python3");
    let status = run_confined(
        &lowering,
        ws.path(),
        &limits_script(&python),
        Launch {
            cgroup_root: Some(scope),
            ..Launch::default()
        },
    );
    let observed = format!(
        "{} {} {} {status}",
        read(ws.path(), "pids.out"),
        read(ws.path(), "memory.out"),
        read(ws.path(), "cpu.out")
    );
    std::fs::write(result, observed).expect("result");
}

fn limits_row() -> Row {
    let results = workspace();
    let result = results.path().join("limits.out");
    let exe = std::env::current_exe().expect("this test binary");
    let output = Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "-p",
            "Delegate=yes",
            "--",
        ])
        .arg(&exe)
        .args([THIS_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(SCOPE_CHILD_ENV, "1")
        .env(SCOPE_RESULT_ENV, &result)
        .reliable_output()
        .expect("systemd-run");
    check(output.status.success(), || {
        format!(
            "limits: the delegated-scope run failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    let observed = std::fs::read_to_string(&result).map_err(|e| format!("limits: {e}"))?;
    let fields: Vec<&str> = observed.split_whitespace().collect();
    let (pids, memory, cpu): (usize, &str, f64) = (
        fields[0].parse().map_err(|e| format!("limits: pids {observed}: {e}"))?,
        fields[1],
        fields[2].parse().map_err(|e| format!("limits: cpu {observed}: {e}"))?,
    );
    check(pids < PIDS_MAX as usize, || {
        format!("limits: pids.max {PIDS_MAX}, but {pids} of {PIDS_ASKED} forks succeeded")
    })?;
    check(memory == "killed", || {
        format!("limits: memory.max did not stop the fill ({memory})")
    })?;
    check(cpu < 0.5, || {
        format!("limits: cpu.max 10%, but a second of work got {cpu}s")
    })?;
    // The control: the same probe on the host.
    let control = workspace();
    run_unconfined(control.path(), &limits_script(&tool("python3")));
    let (pids, memory, cpu) = (
        read(control.path(), "pids.out"),
        read(control.path(), "memory.out"),
        read(control.path(), "cpu.out").parse::<f64>().unwrap_or(0.0),
    );
    check(
        pids == PIDS_ASKED.to_string() && memory == "kept" && cpu > 0.7,
        || {
            format!(
                "limits: the control was limited too (pids {pids}, memory {memory}, cpu {cpu}s; vacuous)"
            )
        },
    )
}

#[test]
fn e2e_linux_local_spec_fields_enforced_inside_sandbox() {
    if std::env::var_os(SCOPE_CHILD_ENV).is_some() {
        let _user_env = scratch_user_env::ScratchUserEnv::new();
        return limits_in_delegated_scope();
    }
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    for program in ["slirp4netns", "nft", "systemd-run"] {
        tool(program);
    }
    let curl = tool("curl");
    let (ip_a, ip_b) = host_addresses();
    let allowed = Listener::bind(ip_a);
    let denied = Listener::bind(ip_b);
    let dns = spawn_dns_upstream(
        ip_a,
        BTreeMap::from([
            ("allowed.test", ip_a),
            ("denied.test", ip_b),
            ("granted.test", ip_a),
        ]),
    );
    let outside = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("outside dir");
    let marker = outside.path().join("outside-the-view");
    std::fs::write(&marker, "x").expect("marker");

    let mut rows: Vec<(String, Row)> = vec![
        ("network none".into(), network_none_row(&curl, &allowed)),
        (
            "network allowlist".into(),
            network_allowlist_row(&curl, &allowed, &denied, dns),
        ),
        (
            "network allowlist cidr-only".into(),
            network_cidr_only_row(&curl, &allowed, &denied),
        ),
        (
            "network allowlist empty".into(),
            network_empty_allowlist_row(&curl, &allowed, &denied),
        ),
        (
            "network brokered".into(),
            network_brokered_row(&curl, &allowed, dns),
        ),
    ];
    rows.extend(host_view_rows(&marker));
    rows.push(("limits".into(), limits_row()));

    // Every row's verdict, on the test's output (a red row names what the
    // probe observed).
    let mut report = std::io::stderr().lock();
    for (row, outcome) in &rows {
        let verdict = outcome.as_ref().map_or_else(|e| format!("RED: {e}"), |()| "green".into());
        let _ = writeln!(report, "{row}: {verdict}");
    }
    drop(report);
    let red: Vec<&String> = rows.iter().filter(|(_, o)| o.is_err()).map(|(r, _)| r).collect();
    assert!(red.is_empty(), "rows not enforced: {red:?} (see above)");
    assert_eq!(rows.len(), 9, "every admitted field has a row");
}

// ---------------------------------------------------------------------------
// An unmeasured field is refused before launch
// ---------------------------------------------------------------------------

/// The child processes of this test process, from `/proc` (every thread's
/// `children` list).
fn children() -> Vec<String> {
    let mut out = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").expect("tasks").flatten() {
        if let Ok(list) = std::fs::read_to_string(task.path().join("children")) {
            out.extend(list.split_whitespace().map(str::to_string));
        }
    }
    out
}

/// The containers the host's container runtime knows, when it has one.
fn containers() -> Option<Vec<String>> {
    for runtime in ["docker", "podman"] {
        if let Ok(output) = Command::new(runtime).args(["ps", "-aq"]).reliable_output() {
            if output.status.success() {
                return Some(
                    String::from_utf8_lossy(&output.stdout).lines().map(str::to_string).collect(),
                );
            }
        }
    }
    None
}

#[test]
fn e2e_backend_refuses_unmeasured_field() {
    let devcontainer = |network: Value| {
        local_spec(|doc| {
            doc["backend"] = json!({ "kind": "devcontainer" });
            doc["network"] = network;
        })
    };
    // The devcontainer kind's defaults on this host: what its unmeasured
    // cells admit.
    let admission = LinuxHostAdmission {
        defaults: Some(devcontainer(json!({ "mode": "none" }))),
        ..LinuxHostAdmission::default()
    };
    let spec = devcontainer(json!({ "mode": "allowlist", "hosts": ["example.com"], "cidrs": [] }));

    let containers_before = containers();
    let children_before = children();
    let refusal = admit_on_linux_host(&spec, &admission).expect_err("an unmeasured field");
    assert_eq!(refusal.field, "network", "{refusal}");
    assert_eq!(refusal.backend.as_str(), "devcontainer");
    assert!(refusal.to_string().contains("network"), "{refusal}");
    // Nothing was started: no child process, no new container.
    assert_eq!(children(), children_before, "admission started a process");
    assert_eq!(
        containers(),
        containers_before,
        "admission created a container"
    );

    // The negative control: the same spec without the allowlist is admitted.
    let admitted = admit_on_linux_host(&devcontainer(json!({ "mode": "none" })), &admission)
        .expect("the defaults are admitted");
    assert_eq!(
        admitted,
        Admitted::Guest(ah_domain_types::sandbox::SandboxKind::Devcontainer)
    );
}
