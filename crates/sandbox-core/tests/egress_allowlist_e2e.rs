// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX8 acceptance: per-host network egress allowlist for third-party Extras.
//!
//! This suite proves the deny-by-default per-host egress enforcement that EX8
//! realizes (the interim nftables-in-netns IP allowlist; see
//! `milestones/Extras.milestones.org`). A third-party Extra session is granted
//! network but restricted to exactly its declared MCP host(s): a non-allowlisted
//! host MUST be genuinely unreachable from inside the sandboxed session, and the
//! allowlisted host MUST stay reachable.
//!
//! # Topology (fully hermetic — no public internet)
//!
//! The sandbox reaches the host via slirp4netns, whose userspace TCP/IP stack
//! preserves the guest's intended destination IP (so an `ip daddr` nftables rule
//! actually discriminates) and connects out from the host network stack. slirp
//! does NOT forward guest connections to host *loopback* (127/8), so the two
//! backend listeners bind to two DISTINCT non-loopback host IP addresses
//! discovered at runtime (e.g. `docker0` / bridge addresses). One IP is
//! allowlisted (A), the other is not (B); the sandbox then proves A reachable
//! and B blocked. slirp4netns itself refuses the host's own addresses
//! (SEC-464), so each launch admits both backends to slirp4netns's host side
//! (`ProcessManager::with_host_reach_admissions`, which installs no allowlist):
//! the nftables allowlist alone decides what gets through.
//!
//! # Self-gating
//!
//! Runs only when the enforcement can genuinely execute here: Linux with an
//! unprivileged user namespace, `slirp4netns` + `nft` on `PATH`, `curl`
//! available, and at least two distinct bindable non-loopback host IPv4
//! addresses. Otherwise it prints a tracked skip. In a properly provisioned
//! sandbox host it RUNS (this is not a vacuous skip).

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use ah_process_output::ReliableOutput;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::os::unix::io::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ci_skip_tracker::skip_void;
use sandbox_core::NamespaceConfig;
use sandbox_core::process::{EgressNetwork, ProcessConfig, ProcessManager};

/// A backend HTTP listener bound to a specific host IP, used as an egress target.
struct Backend {
    ip: Ipv4Addr,
    port: u16,
    hits: Arc<AtomicUsize>,
}

/// Bind a minimal always-200 HTTP listener to `ip:0` and serve it on a detached
/// thread. Returns `None` if the address cannot be bound (IP not locally
/// assignable).
fn spawn_backend(ip: Ipv4Addr) -> Option<Backend> {
    let listener = TcpListener::bind((ip, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_thread = Arc::clone(&hits);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let hits_conn = Arc::clone(&hits_thread);
            thread::spawn(move || {
                hits_conn.fetch_add(1, Ordering::SeqCst);
                // Drain the request line so curl gets a clean response.
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                );
                let _ = stream.flush();
            });
        }
    });
    Some(Backend { ip, port, hits })
}

/// The backends' addresses, admitted to slirp4netns's host side
/// (`ProcessManager::with_host_reach_admissions`). The backends listen on the
/// host's own addresses, which slirp4netns otherwise refuses to reach
/// (SEC-464), and these tests prove what the egress allowlist (nftables, inside
/// the sandbox) lets through and what it drops: slirp4netns must refuse
/// none of them first, or a dropped connection would prove nothing about
/// the allowlist.
fn backend_admissions(ips: &[Ipv4Addr]) -> Vec<EgressNetwork> {
    ips.iter().map(|ip| EgressNetwork::from(IpAddr::V4(*ip))).collect()
}

/// Discover distinct host IPv4 addresses via `ip -4 -o addr show`, neither
/// loopback nor link-local: slirp4netns's host-reach broker refuses a
/// link-local address (`169.254.0.0/16`, an IPv4LL or cloud link's) whatever
/// the launch admits (SEC-464), so a backend bound there could never be
/// reached through the allowlist these tests exercise.
fn host_ipv4_addrs() -> Vec<Ipv4Addr> {
    let out = match StdCommand::new("ip").args(["-4", "-o", "addr", "show"]).reliable_output() {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out);
    let mut addrs: Vec<Ipv4Addr> = Vec::new();
    for line in text.lines() {
        // Format: "<idx>: <ifname>    inet <A.B.C.D>/<mask> ..."
        let mut tokens = line.split_whitespace();
        while let Some(tok) = tokens.next() {
            if tok == "inet" {
                if let Some(cidr) = tokens.next() {
                    if let Some(ip_str) = cidr.split('/').next() {
                        if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                            if !ip.is_loopback() && !ip.is_link_local() && !addrs.contains(&ip) {
                                addrs.push(ip);
                            }
                        }
                    }
                }
            }
        }
    }
    addrs
}

/// Read a numeric id field (`Uid:` / `Gid:`) — the *real* id (first column) —
/// from `/proc/self/status`. Pure std, no external process. Returns `None` if
/// the field is missing (never on Linux).
fn read_self_real_id(prefix: &str) -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(prefix) {
            return rest.split_whitespace().next()?.parse::<u32>().ok();
        }
    }
    None
}

fn binary_on_path(name: &str) -> bool {
    StdCommand::new("sh")
        .arg("-c")
        .arg(format!("command -v {name} >/dev/null 2>&1"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Resolve `curl`'s absolute path so the sandboxed script does not depend on the
/// child's `PATH`.
fn curl_path() -> Option<String> {
    let out = StdCommand::new("sh").arg("-c").arg("command -v curl").reliable_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if p.is_empty() { None } else { Some(p) }
}

/// The EX8 two-directional egress proof: an allowlisted host is REACHABLE and a
/// non-allowlisted host is BLOCKED from inside a third-party Extra's sandboxed
/// session.
#[test]
fn verify_third_party_extra_egress_allowlist_enforced() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // ---- Self-gate on the capabilities the genuine enforcement needs. ----
    if !binary_on_path("slirp4netns") {
        skip_void!("slirp4netns not available — cannot exercise the sandbox egress uplink");
    }
    if !binary_on_path("nft") {
        skip_void!("nft (nftables) not available — cannot install the egress allowlist");
    }
    let Some(curl) = curl_path() else {
        skip_void!("curl not available — cannot probe reachability inside the sandbox");
    };
    let host_ips = host_ipv4_addrs();
    if host_ips.len() < 2 {
        skip_void!(&format!(
            "need >=2 distinct non-loopback host IPv4 addresses for a two-directional \
             IP-allowlist proof, found {host_ips:?}"
        ));
    }

    // ---- Bind two backends on two DISTINCT host IPs (A allowed, B denied). ----
    let mut backends: Vec<Backend> = Vec::new();
    for ip in host_ips {
        if backends.len() == 2 {
            break;
        }
        if let Some(b) = spawn_backend(ip) {
            backends.push(b);
        }
    }
    if backends.len() < 2 {
        skip_void!("could not bind two backend listeners on distinct host IPs");
    }
    let allowed = &backends[0];
    let denied = &backends[1];
    assert_ne!(allowed.ip, denied.ip, "backends must be on distinct IPs");

    // Sanity: both backends are reachable from the HOST before enforcement, so a
    // later in-sandbox failure for B is attributable to the firewall, not a dead
    // listener.
    for b in [allowed, denied] {
        let ok = StdCommand::new(&curl)
            .args([
                "-s",
                "-o",
                "/dev/null",
                "--connect-timeout",
                "2",
                &format!("http://{}:{}/", b.ip, b.port),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(
            ok,
            "control: backend {}:{} must be reachable from host",
            b.ip, b.port
        );
    }
    // Reset hit counters so the post-run assertions reflect ONLY in-sandbox
    // traffic (the control probe above hit both backends once).
    allowed.hits.store(0, Ordering::SeqCst);
    denied.hits.store(0, Ordering::SeqCst);

    // ---- The two-directional probe, run INSIDE the sandboxed session. ----
    // The allowlist admits ONLY the allowed IP. The script waits for the slirp
    // uplink to warm up (tap0), then asserts A reachable AND B blocked. It exits
    // 0 only when BOTH directions hold.
    let script = format!(
        r#"
set -u
A="http://{a_ip}:{a_port}/"
B="http://{b_ip}:{b_port}/"
CURL="{curl}"

# Allowed host must become reachable (tap0 warmup can lag exec).
ok_a=0
i=0
while [ "$i" -lt 40 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 2 "$A"; then ok_a=1; break; fi
    i=$((i+1))
    sleep 0.5
done
if [ "$ok_a" != "1" ]; then
    echo "EX8-FAIL: allowlisted host A ({a_ip}) unreachable" >&2
    exit 10
fi

# Denied host must be blocked (connect refused / dropped -> curl fails).
if "$CURL" -s -o /dev/null --connect-timeout 4 "$B"; then
    echo "EX8-FAIL: non-allowlisted host B ({b_ip}) was REACHABLE — egress not enforced" >&2
    exit 11
fi

echo "EX8-OK: A reachable, B blocked"
exit 0
"#,
        a_ip = allowed.ip,
        a_port = allowed.port,
        b_ip = denied.ip,
        b_port = denied.port,
        curl = curl,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        // Provide PATH so `sh`/`sleep`/`curl` resolve regardless of the inherited
        // environment; the script also calls curl by absolute path defensively.
        env: vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true, // slirp uplink so the allowlisted host is reachable
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        // EX8: the deny-by-default per-host allowlist — ONLY the allowed IP
        // (the static-IP path; EX8b's dynamic host allowlist is exercised by
        // `verify_third_party_extra_dns_egress_allowlist_enforced`).
        egress_allowlist_ips: vec![std::net::IpAddr::V4(allowed.ip)],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config)
        .with_namespace_config(ns_config)
        .with_host_reach_admissions(backend_admissions(&[allowed.ip, denied.ip]));
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "EX8 two-directional egress proof failed: the sandboxed session did not confirm \
         'A reachable AND B blocked' (exit != 0). allowed={}:{} denied={}:{} err={:?}",
        allowed.ip,
        allowed.port,
        denied.ip,
        denied.port,
        result.err()
    );

    // The allowed backend must have actually been hit from inside the sandbox;
    // the denied backend must NOT have received a completed connection. (A dropped
    // SYN never reaches accept(), so `denied.hits` stays 0.)
    assert!(
        allowed.hits.load(Ordering::SeqCst) >= 1,
        "allowlisted backend should have served >=1 request from inside the sandbox"
    );
    assert_eq!(
        denied.hits.load(Ordering::SeqCst),
        0,
        "non-allowlisted backend must NOT have been reached from inside the sandbox"
    );
}

// ==========================================================================
// EX8b: DNS-informed dynamic egress allowlist (toFQDN / dns+nft) acceptance.
// ==========================================================================

/// Bind an always-200 HTTP backend to a *specific* `ip:port` (so two backends
/// on distinct IPs can share one port — the load-bearing property that lets a
/// single hostname's IP rotate between them). Returns `None` if unbindable.
fn spawn_backend_at(ip: Ipv4Addr, port: u16) -> Option<Backend> {
    let listener = TcpListener::bind((ip, port)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_thread = Arc::clone(&hits);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let hits_conn = Arc::clone(&hits_thread);
            thread::spawn(move || {
                hits_conn.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                );
                let _ = stream.flush();
            });
        }
    });
    Some(Backend { ip, port, hits })
}

/// A control HTTP listener whose first hit flips the shared rotation `phase`
/// from 0 → 1 (so the in-guest script deterministically triggers the CDN
/// rotation from the host side, with no timing race). Returns its port and a
/// hit counter.
fn spawn_control(ip: Ipv4Addr, phase: Arc<AtomicU8>) -> Option<(u16, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind((ip, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_thread = Arc::clone(&hits);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            hits_thread.fetch_add(1, Ordering::SeqCst);
            phase.store(1, Ordering::SeqCst);
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK");
            let _ = stream.flush();
        }
    });
    Some((port, hits))
}

/// Minimal DNS QNAME + QTYPE parser (independent of the resolver's own parser,
/// so the test cross-checks it). Returns `(lowercased name without trailing
/// dot, qtype, offset past the question)`.
fn parse_query(msg: &[u8]) -> Option<(String, u16, usize)> {
    if msg.len() < 12 {
        return None;
    }
    let mut pos = 12usize;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = *msg.get(pos)? as usize;
        if len == 0 {
            pos += 1;
            break;
        }
        if len & 0xc0 != 0 {
            return None; // no compression in a question
        }
        let start = pos + 1;
        let end = start + len;
        labels.push(String::from_utf8_lossy(msg.get(start..end)?).into_owned());
        pos = end;
    }
    let qtype = u16::from_be_bytes([*msg.get(pos)?, *msg.get(pos + 1)?]);
    Some((labels.join(".").to_ascii_lowercase(), qtype, pos + 4))
}

/// Build a DNS response echoing the query header+question, with the given flags
/// byte pair and answer records appended (already wire-encoded).
fn build_response(
    query: &[u8],
    qend: usize,
    flags: [u8; 2],
    ancount: u16,
    answers: &[u8],
) -> Vec<u8> {
    let mut resp = query[..qend].to_vec();
    resp[2] = flags[0];
    resp[3] = flags[1];
    resp[6..8].copy_from_slice(&ancount.to_be_bytes());
    resp[8..12].copy_from_slice(&[0, 0, 0, 0]); // NSCOUNT + ARCOUNT = 0
    resp.extend_from_slice(answers);
    resp
}

/// One A record pointing the question name (compression pointer to offset 12)
/// at `ip` with the given TTL.
fn a_record(ip: Ipv4Addr, ttl: u32) -> Vec<u8> {
    let mut r = Vec::new();
    r.extend_from_slice(&[0xc0, 0x0c]); // NAME → pointer to question at offset 12
    r.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
    r.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
    r.extend_from_slice(&ttl.to_be_bytes());
    r.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
    r.extend_from_slice(&ip.octets());
    r
}

/// A controlled upstream DNS stub bound to a host IP. It answers only
/// `allowed.test` A-queries — returning `ip_a` while `phase == 0` and `ip_b`
/// once `phase == 1` (the CDN rotation) — and NODATA for AAAA so the guest
/// falls back to A. Everything else is NXDOMAIN. TTL is 1s so the nftables
/// element timeout is governed by the resolver's min-TTL floor.
fn spawn_stub_dns(
    ip: Ipv4Addr,
    phase: Arc<AtomicU8>,
    ip_a: Ipv4Addr,
    ip_b: Ipv4Addr,
) -> Option<u16> {
    let sock = UdpSocket::bind((ip, 0)).ok()?;
    let port = sock.local_addr().ok()?.port();
    thread::spawn(move || {
        let mut buf = [0u8; 1500];
        loop {
            let Ok((n, src)) = sock.recv_from(&mut buf) else {
                continue;
            };
            let query = &buf[..n];
            let Some((name, qtype, qend)) = parse_query(query) else {
                continue;
            };
            let name = name.trim_end_matches('.').to_string();
            let resp = if qtype == 28 {
                // AAAA → NODATA (QR|RD|RA, RCODE 0, no answers).
                build_response(query, qend, [0x81, 0x80], 0, &[])
            } else if qtype == 1 && name == "allowed.test" {
                let ip = if phase.load(Ordering::SeqCst) == 0 {
                    ip_a
                } else {
                    ip_b
                };
                build_response(query, qend, [0x81, 0x80], 1, &a_record(ip, 1))
            } else {
                // NXDOMAIN (QR|RD|RA + RCODE 3).
                build_response(query, qend, [0x81, 0x83], 0, &[])
            };
            let _ = sock.send_to(&resp, src);
        }
    });
    Some(port)
}

/// **EX8b acceptance:** the DNS-informed dynamic egress allowlist proves three
/// things from inside a third-party Extra's sandboxed session:
///
/// 1. **Allow:** an allowlisted hostname resolves through the in-netns filtering
///    resolver and the guest connects to the resolved IP.
/// 2. **Deny:** a non-allowlisted hostname returns `NXDOMAIN` (guest cannot
///    resolve) AND a direct connect to a non-allowlisted IP is dropped
///    (deny-by-default).
/// 3. **CDN rotation (the load-bearing improvement over static EX8):** the
///    upstream answer for the allowlisted hostname changes to a NEW IP;
///    re-resolution admits it dynamically and the guest reaches the NEW IP,
///    while the OLD IP falls out of the timeout set and becomes unreachable.
#[test]
fn verify_third_party_extra_dns_egress_allowlist_enforced() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // ---- Self-gate on the capabilities the genuine enforcement needs. ----
    if !binary_on_path("slirp4netns") {
        skip_void!("slirp4netns not available — cannot exercise the sandbox egress uplink");
    }
    if !binary_on_path("nft") {
        skip_void!("nft (nftables) not available — cannot install the dynamic egress allowlist");
    }
    let Some(curl) = curl_path() else {
        skip_void!("curl not available — cannot probe reachability inside the sandbox");
    };
    let host_ips = host_ipv4_addrs();
    if host_ips.len() < 2 {
        skip_void!(&format!(
            "need >=2 distinct non-loopback host IPv4 addresses for the DNS-informed \
             allow/deny/rotation proof, found {host_ips:?}"
        ));
    }
    let ip_a = host_ips[0];
    let ip_b = host_ips[1];

    // ---- Two backends on DISTINCT IPs but the SAME port, so `allowed.test`
    // can rotate its single A answer between them. ----
    let Some(backend_a) = spawn_backend_at(ip_a, 0) else {
        skip_void!("could not bind backend A");
    };
    let shared_port = backend_a.port;
    let Some(backend_b) = spawn_backend_at(ip_b, shared_port) else {
        skip_void!("could not bind backend B on the shared port");
    };
    assert_ne!(
        backend_a.ip, backend_b.ip,
        "backends must be on distinct IPs"
    );

    // ---- The controlled upstream DNS stub + the rotation control endpoint. ----
    let phase = Arc::new(AtomicU8::new(0));
    let Some(stub_port) = spawn_stub_dns(ip_a, Arc::clone(&phase), ip_a, ip_b) else {
        skip_void!("could not bind the stub upstream DNS server");
    };
    let Some((ctrl_port, ctrl_hits)) = spawn_control(ip_a, Arc::clone(&phase)) else {
        skip_void!("could not bind the rotation control endpoint");
    };

    // Sanity: both backends reachable from the HOST before enforcement, so an
    // in-sandbox failure is attributable to the firewall, not a dead listener.
    for (ip, port) in [(ip_a, shared_port), (ip_b, shared_port)] {
        let ok = StdCommand::new(&curl)
            .args([
                "-s",
                "-o",
                "/dev/null",
                "--connect-timeout",
                "2",
                &format!("http://{ip}:{port}/"),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(
            ok,
            "control: backend {ip}:{port} must be reachable from host"
        );
    }
    backend_a.hits.store(0, Ordering::SeqCst);
    backend_b.hits.store(0, Ordering::SeqCst);

    // Element timeout floor (seconds) and the phase-3 wait that must exceed it
    // so the OLD IP genuinely falls out of the dynamic set.
    let min_ttl: u32 = 6;
    let expiry_wait: u32 = 9;

    let script = format!(
        r#"
set -u
CURL="{curl}"
AH="http://allowed.test:{port}/"
DEN="http://denied.test:{port}/"
IPA="http://{ip_a}:{port}/"
IPB="http://{ip_b}:{port}/"
CTRL="http://{ip_a}:{ctrl_port}/rotate"

# --- Phase 1: allow. Allowlisted host resolves via the in-netns resolver and
# is reachable (tolerating slirp/tap0 warmup). ---
ok=0; i=0
while [ "$i" -lt 60 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 2 "$AH"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then echo "EX8b-FAIL: allowed.test unreachable (phase1)" >&2; exit 10; fi

# --- Phase 1: deny. Non-allowlisted host must NXDOMAIN (curl resolve failure). ---
if "$CURL" -s -o /dev/null --connect-timeout 3 "$DEN"; then
    echo "EX8b-FAIL: denied.test resolved/reachable — DNS filter not enforced" >&2; exit 11
fi

# --- Phase 1: deny-by-default. Direct connect to non-allowlisted IP_B blocked. ---
if "$CURL" -s -o /dev/null --connect-timeout 3 "$IPB"; then
    echo "EX8b-FAIL: non-allowlisted IP {ip_b} reachable — deny-by-default broken" >&2; exit 12
fi

# --- Rotate the upstream answer (allowed.test -> IP_B) via the control hit. ---
if ! "$CURL" -s -o /dev/null --connect-timeout 3 "$CTRL"; then
    echo "EX8b-FAIL: could not reach control endpoint to rotate" >&2; exit 13
fi

# --- Phase 2: CDN rotation. Re-resolution admits the NEW IP; guest reaches it. ---
ok=0; i=0
while [ "$i" -lt 20 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 2 "$AH"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then echo "EX8b-FAIL: allowed.test unreachable after rotation" >&2; exit 14; fi
if ! "$CURL" -s -o /dev/null --connect-timeout 3 "$IPB"; then
    echo "EX8b-FAIL: rotated-in IP {ip_b} not admitted to the dynamic set" >&2; exit 15
fi

# --- Phase 3: the OLD IP falls out after the timeout. Wait > element timeout
# without re-resolving IP_A, refresh IP_B, then assert IP_A blocked. ---
sleep {expiry_wait}
"$CURL" -s -o /dev/null --connect-timeout 2 "$AH" || true   # refresh IP_B
if "$CURL" -s -o /dev/null --connect-timeout 3 "$IPA"; then
    echo "EX8b-FAIL: stale IP {ip_a} still reachable after timeout — set did not expire" >&2; exit 16
fi
if ! "$CURL" -s -o /dev/null --connect-timeout 3 "$IPB"; then
    echo "EX8b-FAIL: current IP {ip_b} unreachable (phase3)" >&2; exit 17
fi

echo "EX8b-OK: allow + deny + CDN-rotation proven"
exit 0
"#,
        curl = curl,
        port = shared_port,
        ip_a = ip_a,
        ip_b = ip_b,
        ctrl_port = ctrl_port,
        expiry_wait = expiry_wait,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        // EX8b: the DNS-informed dynamic allowlist — declared HOST, not IPs.
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec!["allowed.test".to_string()],
        // Forward allowed queries to the controlled stub instead of slirp's
        // 10.0.2.3, so the upstream answer (and its rotation) is test-driven.
        dns_upstream: Some(std::net::SocketAddr::from((ip_a, stub_port))),
        dns_min_ttl_secs: Some(min_ttl),
        resolver_control_fd: None,
    };

    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    // `allowed.test` resolves to this host's own address, which the resolver
    // refuses as DNS rebinding unless the operator lists the name: the test
    // stands for the operator here.
    let manager = ProcessManager::with_config(config)
        .with_namespace_config(ns_config)
        .with_internal_answer_allowlist(vec!["allowed.test".to_string()])
        .with_host_reach_admissions(backend_admissions(&[ip_a, ip_b]));
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "EX8b DNS-informed egress proof failed: the sandboxed session did not confirm \
         allow + deny + CDN-rotation (exit != 0). ip_a={ip_a} ip_b={ip_b} port={shared_port} \
         stub_port={stub_port} err={:?}",
        result.err()
    );

    // The allowlisted host was reached at IP_A (phase 1) and, after rotation, at
    // IP_B (phase 2/3); the control endpoint flipped the rotation exactly once.
    assert!(
        backend_a.hits.load(Ordering::SeqCst) >= 1,
        "backend A (initial allowed IP) should have served >=1 request from the sandbox"
    );
    assert!(
        backend_b.hits.load(Ordering::SeqCst) >= 1,
        "backend B (rotated-in allowed IP) should have served >=1 request from the sandbox"
    );
    assert!(
        ctrl_hits.load(Ordering::SeqCst) >= 1,
        "the rotation control endpoint should have been hit from the sandbox"
    );
}

// ==========================================================================
// EG0: Egress broker — the agent-requests-a-domain ask → approve → grant
// vertical, proven end-to-end against the live in-netns resolver.
// ==========================================================================

/// A controlled upstream DNS stub for the EG0 test. It answers:
/// - `grant-me.signal` (A) → flips `signal` to 1 (the guest's out-of-band poke
///   that it has finished proving the deny-state) and returns a throwaway IP;
/// - `allowed.test` (A) → the allowlisted-once-granted host, returns `ip_target`;
/// - AAAA (any) → NODATA (so glibc falls back to A);
/// - everything else → NXDOMAIN.
///
/// Note the resolver only ever forwards a QNAME the *allowlist* admits, so
/// `allowed.test` reaches this stub only AFTER the broker grant lands.
fn spawn_grant_stub_dns(ip: Ipv4Addr, signal: Arc<AtomicU8>, ip_target: Ipv4Addr) -> Option<u16> {
    let sock = UdpSocket::bind((ip, 0)).ok()?;
    let port = sock.local_addr().ok()?.port();
    let throwaway = Ipv4Addr::new(192, 0, 2, 1); // TEST-NET-1, unreachable
    thread::spawn(move || {
        let mut buf = [0u8; 1500];
        loop {
            let Ok((n, src)) = sock.recv_from(&mut buf) else {
                continue;
            };
            let query = &buf[..n];
            let Some((name, qtype, qend)) = parse_query(query) else {
                continue;
            };
            let name = name.trim_end_matches('.').to_string();
            let resp = if qtype == 28 {
                build_response(query, qend, [0x81, 0x80], 0, &[]) // AAAA NODATA
            } else if qtype == 1 && name == "grant-me.signal" {
                signal.store(1, Ordering::SeqCst);
                build_response(query, qend, [0x81, 0x80], 1, &a_record(throwaway, 1))
            } else if qtype == 1 && name == "allowed.test" {
                build_response(query, qend, [0x81, 0x80], 1, &a_record(ip_target, 60))
            } else {
                build_response(query, qend, [0x81, 0x83], 0, &[]) // NXDOMAIN
            };
            let _ = sock.send_to(&resp, src);
        }
    });
    Some(port)
}

/// **EG0 acceptance:** the full agent-requests-a-domain vertical, end-to-end.
///
/// A sandboxed session starts with the DNS-informed egress allowlist active but
/// **without** host `H` (`allowed.test`). From inside the session `H` does not
/// resolve (NXDOMAIN) and its IP is blocked (deny-by-default). The guest then
/// signals it has proven the deny-state; the host drives the real egress broker
/// — `request-domain` raises a `DomainApprovalRequest` on the reused
/// `PendingRegistry` and BLOCKS; the test approves it (`resolve(id, Allow)`); the
/// broker's grant application sends `AddHost{H}` to the resolver control socket.
/// The guest then observes `H` resolve AND its egress open, while a
/// still-non-allowlisted host `H2` (`denied.test`) stays NXDOMAIN+blocked.
///
/// This is the load-bearing proof that **approval → grant → live egress** works:
/// the broker, the reused approval bus, the resolver runtime control channel, and
/// the mutable allowlist are all exercised together against the real sandbox.
#[test]
fn verify_agent_domain_request_grants_egress() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use ah_egress_broker::{ControlSocketGrantSink, request_domain};
    use ah_sudo_broker::{
        ApprovalDecider, ApprovalOutcome, Broker, BrokerConfig, Decision, DomainApprovalRequest,
        EgressGrantSink, PendingRegistry, PolicyScope, SOCKET_ENV,
    };

    // ---- Self-gate on the capabilities the genuine enforcement needs. ----
    if !binary_on_path("slirp4netns") {
        skip_void!("slirp4netns not available — cannot exercise the sandbox egress uplink");
    }
    if !binary_on_path("nft") {
        skip_void!("nft (nftables) not available — cannot install the dynamic egress allowlist");
    }
    let Some(curl) = curl_path() else {
        skip_void!("curl not available — cannot probe reachability inside the sandbox");
    };
    let host_ips = host_ipv4_addrs();
    if host_ips.is_empty() {
        skip_void!("need >=1 non-loopback host IPv4 address for the ask→grant egress proof");
    }
    let ip_a = host_ips[0];

    // ---- The target backend `allowed.test` will resolve to once granted. ----
    let Some(backend_a) = spawn_backend_at(ip_a, 0) else {
        skip_void!("could not bind the target backend");
    };
    let target_port = backend_a.port;

    // Sanity: the backend is reachable from the HOST before enforcement, so an
    // in-sandbox failure is attributable to the firewall, not a dead listener.
    let host_ok = StdCommand::new(&curl)
        .args([
            "-s",
            "-o",
            "/dev/null",
            "--connect-timeout",
            "2",
            &format!("http://{ip_a}:{target_port}/"),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(
        host_ok,
        "control: target backend must be reachable from host"
    );
    backend_a.hits.store(0, Ordering::SeqCst);

    // ---- The controlled upstream DNS stub + the grant signal. ----
    let signal = Arc::new(AtomicU8::new(0));
    let Some(stub_port) = spawn_grant_stub_dns(ip_a, Arc::clone(&signal), ip_a) else {
        skip_void!("could not bind the stub upstream DNS server");
    };

    // ---- The resolver runtime control channel: one socketpair end goes to the
    // resolver (inherited across the sandbox forks; the guest never holds it),
    // the other stays with the trusted broker's grant sink. ----
    let (broker_control_end, resolver_control_end) =
        UnixStream::pair().expect("resolver control socketpair");
    // Leak the resolver end's fd so it stays open for inheritance by the resolver
    // fork; the guest `exec`s with only stdio (CLOEXEC drops this fd from it).
    let resolver_control_fd = resolver_control_end.into_raw_fd();

    // ---- Stand up the REAL consolidated broker (EG2a): the ONE guest↔host
    // request socket, serving `RequestKind::Domain` via the reused
    // PendingRegistry approval bus + the control-socket grant sink that opens
    // egress on approval. It is domain-only here (`arm_sudo = false`): no sudo
    // credential is taken, only domain requests are served. ----
    let broker_dir = tempfile::tempdir().expect("broker tempdir");
    let broker_socket = broker_dir.path().join("request-broker.sock");
    let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
    let grant_sink: Arc<dyn EgressGrantSink> =
        Arc::new(ControlSocketGrantSink::new(broker_control_end));
    let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> = Arc::new(registry.clone());
    let mut broker_cfg = BrokerConfig::new(broker_socket.clone(), String::new(), false);
    broker_cfg.session_id = "eg0-e2e".to_string();
    broker_cfg.arm_sudo = false;
    let broker = Arc::new(
        Broker::bind_with_domain(broker_cfg, Some((decider, grant_sink)))
            .expect("bind request broker"),
    );
    let broker_stop = broker.stop_flag();
    let serve_broker = Arc::clone(&broker);
    let serve_handle = thread::spawn(move || {
        let _ = serve_broker.serve();
    });

    // The `request-domain` client resolves the ONE broker from this env var.
    // SAFETY: single-threaded at this point in the test; the value is a path.
    unsafe { std::env::set_var(SOCKET_ENV, &broker_socket) };

    // ---- The grant orchestrator: on the guest's signal, drive the real
    // ask→approve→grant flow (agent requests, human approves, broker grants). ----
    let grant_granted = Arc::new(AtomicBool::new(false));
    let saw_request = Arc::new(AtomicBool::new(false));
    {
        let signal = Arc::clone(&signal);
        let registry = registry.clone();
        let grant_granted = Arc::clone(&grant_granted);
        let saw_request = Arc::clone(&saw_request);
        thread::spawn(move || {
            // Wait for the guest to prove the deny-state and poke the signal.
            let deadline = Instant::now() + Duration::from_secs(60);
            while signal.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if signal.load(Ordering::SeqCst) == 0 {
                return; // guest never signalled; the test will fail on its own
            }

            // The "human" approves the pending request as soon as it arrives.
            let registry_h = registry.clone();
            let saw_request_h = Arc::clone(&saw_request);
            let human = thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    let pending = registry_h.list_pending();
                    if let Some(req) = pending.first() {
                        saw_request_h.store(true, Ordering::SeqCst);
                        registry_h.resolve(
                            req.id,
                            ApprovalOutcome::decision(Decision::AllowPersist {
                                scope: PolicyScope::Session,
                            }),
                        );
                        return req.host.clone();
                    }
                    if Instant::now() >= deadline {
                        return String::new();
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            });

            // The "agent" requests the domain; this BLOCKS on the broker until the
            // human approves, then the broker applies the AddHost grant.
            let result = request_domain("allowed.test", "reach the allowed backend", None);
            let _ = human.join();
            grant_granted.store(result.granted, Ordering::SeqCst);
        });
    }

    // ---- The in-sandbox proof: deny → signal → grant → allow, H2 stays blocked. ----
    let script = format!(
        r#"
set -u
CURL="{curl}"
AH="http://allowed.test:{port}/"
DEN="http://denied.test:{port}/"
IPA="http://{ip_a}:{port}/"
SIG="http://grant-me.signal:{port}/"

# --- Phase 1 (deny, the starting state). The sandbox only execs us AFTER the
# filtering resolver signals readiness, so DNS is already live here. We must NOT
# touch the grant-signal host yet (that would trigger the grant prematurely). ---

# allowed.test must NXDOMAIN (not in the initial allowlist) → curl fails.
if "$CURL" -s -o /dev/null --connect-timeout 3 "$AH"; then
    echo "EG0-FAIL: allowed.test reachable BEFORE grant" >&2; exit 10
fi
# denied.test must NXDOMAIN.
if "$CURL" -s -o /dev/null --connect-timeout 3 "$DEN"; then
    echo "EG0-FAIL: denied.test reachable (should be NXDOMAIN)" >&2; exit 11
fi
# Direct connect to the target IP must be blocked (deny-by-default).
if "$CURL" -s -o /dev/null --connect-timeout 3 "$IPA"; then
    echo "EG0-FAIL: target IP reachable before grant — deny-by-default broken" >&2; exit 12
fi

# --- Signal the host to run the ask→approve→grant flow (a DNS query for the
# sentinel reaches the stub upstream, which flips the grant signal). ---
"$CURL" -s -o /dev/null --connect-timeout 2 "$SIG" || true

# --- Phase 2 (allow). Poll allowed.test until the broker grant lands: the
# resolver now forwards it, admits its IP, and the connection succeeds. ---
ok=0; i=0
while [ "$i" -lt 60 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 2 "$AH"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then echo "EG0-FAIL: allowed.test unreachable AFTER grant" >&2; exit 13; fi

# --- H2 stays blocked: a still-non-allowlisted host must remain NXDOMAIN. ---
if "$CURL" -s -o /dev/null --connect-timeout 3 "$DEN"; then
    echo "EG0-FAIL: denied.test reachable after grant — grant widened too much" >&2; exit 14
fi

echo "EG0-OK: deny -> approve -> grant -> live egress; H2 still blocked"
exit 0
"#,
        curl = curl,
        port = target_port,
        ip_a = ip_a,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        // EG0: start WITHOUT allowed.test — only the out-of-band grant signal
        // host is initially admitted; allowed.test is granted at runtime.
        egress_allowlist_hosts: vec!["grant-me.signal".to_string()],
        dns_upstream: Some(std::net::SocketAddr::from((ip_a, stub_port))),
        dns_min_ttl_secs: Some(30),
        // The trusted resolver control channel the broker's grant application
        // writes AddHost to.
        resolver_control_fd: Some(resolver_control_fd),
    };

    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    // `allowed.test` resolves to this host's own address, which the resolver
    // refuses as DNS rebinding unless the operator lists the name: the test
    // stands for the operator here.
    let manager = ProcessManager::with_config(config)
        .with_namespace_config(ns_config)
        .with_internal_answer_allowlist(vec!["allowed.test".to_string()])
        .with_host_reach_admissions(backend_admissions(&[ip_a]));
    let result = manager.exec_as_pid1();

    // Tear the broker down.
    broker_stop.store(true, Ordering::SeqCst);
    let _ = serve_handle.join();

    assert!(
        result.is_ok(),
        "EG0 ask→grant egress proof failed: the sandboxed session did not confirm \
         deny → grant → live egress (exit != 0). ip_a={ip_a} target_port={target_port} \
         stub_port={stub_port} broker_socket={} err={:?}",
        broker_socket.display(),
        result.err()
    );

    // The broker really ran the ask→approve→grant flow (not a bypass).
    assert!(
        saw_request.load(Ordering::SeqCst),
        "the egress broker should have raised a DomainApprovalRequest on the PendingRegistry"
    );
    assert!(
        grant_granted.load(Ordering::SeqCst),
        "request-domain should have returned granted after human approval"
    );
    // The allowlisted-once-granted backend was actually reached from the sandbox.
    assert!(
        backend_a.hits.load(Ordering::SeqCst) >= 1,
        "the granted host's backend should have served >=1 request from inside the sandbox"
    );
}

// ==========================================================================
// EG4: the egress firewall MUST install under the PRODUCTION non-root uid_map.
//
// Every test above builds the sandbox with `uid_map: None`, so the grandchild
// runs as ns-root (euid 0) where execve'ing `ip`/`nft` RETAINS capabilities.
// Production (`create_sandbox` in `crates/ah-cli/src/sandbox.rs`) instead sets
// `uid_map = "<real_uid> <real_uid> 1"`, so the grandchild is NON-ROOT inside
// the user namespace. A non-root euid execve of a file with no file-capabilities
// ZEROES the permitted+effective cap sets, so before EG4 the exec'd `ip`/`nft`
// lost CAP_NET_ADMIN and the firewall fail-closed (session aborted with EPERM:
// "RTNETLINK: Operation not permitted" / "cache initialization failed").
//
// These two cells rebuild the EX8 (static) and EX8b (dynamic) proofs but under
// the EXACT production uid mapping, so they would have caught EG4 and now guard
// against its regression. EG4's fix raises CAP_NET_ADMIN into the ambient set of
// the forked `ip`/`nft` children (see `raise_net_admin_ambient`), so the exec
// keeps the capability the grandchild's in-process syscalls already had.
// ==========================================================================

/// Build the production non-root user-namespace mapping (`<real_id> <real_id>
/// 1`) — identity-mapping the caller's own uid/gid, so the sandbox runs
/// **non-root inside the userns**, exactly like `create_sandbox`. Returns `None`
/// (with a tracked skip printed by the caller) when the caller is uid 0, because
/// then the mapping is ns-root and would not exercise the cap-drop-on-execve
/// path this cell exists to prove.
fn production_nonroot_uid_gid_map() -> Option<(String, String)> {
    let uid = read_self_real_id("Uid:")?;
    let gid = read_self_real_id("Gid:")?;
    if uid == 0 {
        return None;
    }
    Some((format!("{uid} {uid} 1"), format!("{gid} {gid} 1")))
}

/// **EG4 (static / EX8) acceptance under the production uid_map.** The
/// deny-by-default per-host IP allowlist installs AND enforces when the sandbox
/// runs NON-ROOT inside its user namespace: an allowlisted host is REACHABLE and
/// a non-allowlisted host is BLOCKED. This is the load-bearing regression test —
/// it drives the same firewall-install code path production uses (loopback via
/// `ip`, ruleset via `nft`), but under `uid_map = "<uid> <uid> 1"`, so the
/// EG4 cap-drop-on-execve bug can never hide behind `uid_map: None` again.
#[test]
fn verify_egress_firewall_installs_under_nonroot_uid_map() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // ---- Self-gate on the capabilities the genuine enforcement needs. ----
    if !binary_on_path("slirp4netns") {
        skip_void!("slirp4netns not available — cannot exercise the sandbox egress uplink");
    }
    if !binary_on_path("nft") {
        skip_void!("nft (nftables) not available — cannot install the egress allowlist");
    }
    let Some(curl) = curl_path() else {
        skip_void!("curl not available — cannot probe reachability inside the sandbox");
    };
    let Some((uid_map, gid_map)) = production_nonroot_uid_gid_map() else {
        skip_void!(
            "running as uid 0 — the production non-root uid_map cannot be exercised as root \
             (mapping would be ns-root, not the cap-drop-on-execve case EG4 fixes)"
        );
    };
    let host_ips = host_ipv4_addrs();
    if host_ips.len() < 2 {
        skip_void!(&format!(
            "need >=2 distinct non-loopback host IPv4 addresses for a two-directional \
             IP-allowlist proof, found {host_ips:?}"
        ));
    }

    // ---- Bind two backends on two DISTINCT host IPs (A allowed, B denied). ----
    let mut backends: Vec<Backend> = Vec::new();
    for ip in host_ips {
        if backends.len() == 2 {
            break;
        }
        if let Some(b) = spawn_backend(ip) {
            backends.push(b);
        }
    }
    if backends.len() < 2 {
        skip_void!("could not bind two backend listeners on distinct host IPs");
    }
    let allowed = &backends[0];
    let denied = &backends[1];
    assert_ne!(allowed.ip, denied.ip, "backends must be on distinct IPs");

    // Sanity: both reachable from the HOST before enforcement.
    for b in [allowed, denied] {
        let ok = StdCommand::new(&curl)
            .args([
                "-s",
                "-o",
                "/dev/null",
                "--connect-timeout",
                "2",
                &format!("http://{}:{}/", b.ip, b.port),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(
            ok,
            "control: backend {}:{} must be reachable from host",
            b.ip, b.port
        );
    }
    allowed.hits.store(0, Ordering::SeqCst);
    denied.hits.store(0, Ordering::SeqCst);

    let script = format!(
        r#"
set -u
A="http://{a_ip}:{a_port}/"
B="http://{b_ip}:{b_port}/"
CURL="{curl}"

ok_a=0
i=0
while [ "$i" -lt 40 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 2 "$A"; then ok_a=1; break; fi
    i=$((i+1))
    sleep 0.5
done
if [ "$ok_a" != "1" ]; then
    echo "EG4-FAIL: allowlisted host A ({a_ip}) unreachable" >&2
    exit 10
fi

if "$CURL" -s -o /dev/null --connect-timeout 4 "$B"; then
    echo "EG4-FAIL: non-allowlisted host B ({b_ip}) was REACHABLE — egress not enforced" >&2
    exit 11
fi

echo "EG4-OK: A reachable, B blocked (non-root uid_map)"
exit 0
"#,
        a_ip = allowed.ip,
        a_port = allowed.port,
        b_ip = denied.ip,
        b_port = denied.port,
        curl = curl,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![std::net::IpAddr::V4(allowed.ip)],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    // THE load-bearing difference from every EX8/EG0 cell: the PRODUCTION
    // non-root user-namespace mapping (`create_sandbox`'s `<uid> <uid> 1`),
    // NOT `uid_map: None`.
    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: Some(uid_map),
        gid_map: Some(gid_map),
    };

    let manager = ProcessManager::with_config(config)
        .with_namespace_config(ns_config)
        .with_host_reach_admissions(backend_admissions(&[allowed.ip, denied.ip]));
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "EG4 regression: the egress firewall failed to install/enforce under the PRODUCTION \
         non-root uid_map (loopback + nft must succeed via ambient CAP_NET_ADMIN, not abort with \
         'Operation not permitted'). allowed={}:{} denied={}:{} err={:?}",
        allowed.ip,
        allowed.port,
        denied.ip,
        denied.port,
        result.err()
    );

    assert!(
        allowed.hits.load(Ordering::SeqCst) >= 1,
        "allowlisted backend should have served >=1 request from inside the non-root sandbox"
    );
    assert_eq!(
        denied.hits.load(Ordering::SeqCst),
        0,
        "non-allowlisted backend must NOT have been reached from inside the non-root sandbox"
    );
}

/// **EG4 (dynamic / EX8b) acceptance under the production uid_map.** Proves the
/// DNS-informed dynamic path also installs and enforces when the sandbox runs
/// non-root: the in-netns filtering resolver (forked from the same non-root
/// grandchild) installs the ruleset (`load_nft_ruleset`) and, on an allowed
/// resolution, populates the dynamic set via `nft add element`
/// (`populate_nft_sets`) — the grant path that OPENS egress. Under the
/// non-root uid_map both `nft` invocations must retain CAP_NET_ADMIN (ambient),
/// or the allowed host would resolve but stay unreachable.
///
/// Kept deliberately allow+deny only (no CDN rotation / timeout expiry) to
/// isolate the capability property with minimal timing surface;
/// `verify_third_party_extra_dns_egress_allowlist_enforced` covers rotation.
#[test]
fn verify_dynamic_egress_firewall_installs_under_nonroot_uid_map() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !binary_on_path("slirp4netns") {
        skip_void!("slirp4netns not available — cannot exercise the sandbox egress uplink");
    }
    if !binary_on_path("nft") {
        skip_void!("nft (nftables) not available — cannot install the dynamic egress allowlist");
    }
    let Some(curl) = curl_path() else {
        skip_void!("curl not available — cannot probe reachability inside the sandbox");
    };
    let Some((uid_map, gid_map)) = production_nonroot_uid_gid_map() else {
        skip_void!(
            "running as uid 0 — the production non-root uid_map cannot be exercised as root"
        );
    };
    let host_ips = host_ipv4_addrs();
    if host_ips.len() < 2 {
        skip_void!(&format!(
            "need >=2 distinct non-loopback host IPv4 addresses for the DNS-informed \
             allow/deny proof, found {host_ips:?}"
        ));
    }
    let ip_a = host_ips[0];
    let ip_b = host_ips[1];

    // One backend for `allowed.test` (resolves to ip_a); ip_b is the
    // never-allowlisted direct-connect target for the deny-by-default probe.
    let Some(backend_a) = spawn_backend_at(ip_a, 0) else {
        skip_void!("could not bind backend A");
    };
    let shared_port = backend_a.port;
    let Some(backend_b) = spawn_backend_at(ip_b, shared_port) else {
        skip_void!("could not bind backend B on the shared port");
    };

    // Controlled upstream DNS stub. `phase` stays 0 (no rotation): `allowed.test`
    // always resolves to ip_a.
    let phase = Arc::new(AtomicU8::new(0));
    let Some(stub_port) = spawn_stub_dns(ip_a, Arc::clone(&phase), ip_a, ip_b) else {
        skip_void!("could not bind the stub upstream DNS server");
    };

    for (ip, port) in [(ip_a, shared_port), (ip_b, shared_port)] {
        let ok = StdCommand::new(&curl)
            .args([
                "-s",
                "-o",
                "/dev/null",
                "--connect-timeout",
                "2",
                &format!("http://{ip}:{port}/"),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(
            ok,
            "control: backend {ip}:{port} must be reachable from host"
        );
    }
    backend_a.hits.store(0, Ordering::SeqCst);
    backend_b.hits.store(0, Ordering::SeqCst);

    let script = format!(
        r#"
set -u
CURL="{curl}"
AH="http://allowed.test:{port}/"
DEN="http://denied.test:{port}/"
IPB="http://{ip_b}:{port}/"

# Allow: allowlisted host resolves via the in-netns resolver, whose `nft add
# element` (under the non-root uid_map) admits its IP → reachable.
ok=0; i=0
while [ "$i" -lt 60 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 2 "$AH"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then echo "EG4b-FAIL: allowed.test unreachable — dynamic set not populated" >&2; exit 10; fi

# Deny: non-allowlisted host NXDOMAINs (resolver refuses to forward).
if "$CURL" -s -o /dev/null --connect-timeout 3 "$DEN"; then
    echo "EG4b-FAIL: denied.test resolved/reachable — DNS filter not enforced" >&2; exit 11
fi

# Deny-by-default: direct connect to a non-allowlisted IP is dropped.
if "$CURL" -s -o /dev/null --connect-timeout 3 "$IPB"; then
    echo "EG4b-FAIL: non-allowlisted IP {ip_b} reachable — deny-by-default broken" >&2; exit 12
fi

echo "EG4b-OK: allow + deny proven under non-root uid_map"
exit 0
"#,
        curl = curl,
        port = shared_port,
        ip_b = ip_b,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec!["allowed.test".to_string()],
        dns_upstream: Some(std::net::SocketAddr::from((ip_a, stub_port))),
        dns_min_ttl_secs: Some(30),
        resolver_control_fd: None,
    };

    // Production non-root user-namespace mapping.
    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: Some(uid_map),
        gid_map: Some(gid_map),
    };

    // `allowed.test` resolves to this host's own address, which the resolver
    // refuses as DNS rebinding unless the operator lists the name: the test
    // stands for the operator here.
    let manager = ProcessManager::with_config(config)
        .with_namespace_config(ns_config)
        .with_internal_answer_allowlist(vec!["allowed.test".to_string()])
        .with_host_reach_admissions(backend_admissions(&[ip_a, ip_b]));
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "EG4 regression (dynamic): the DNS-informed egress firewall failed to install/enforce \
         under the PRODUCTION non-root uid_map — the resolver's `nft add element` grant path must \
         retain CAP_NET_ADMIN (ambient). ip_a={ip_a} ip_b={ip_b} port={shared_port} \
         stub_port={stub_port} err={:?}",
        result.err()
    );

    assert!(
        backend_a.hits.load(Ordering::SeqCst) >= 1,
        "allowlisted host's backend should have served >=1 request from the non-root sandbox"
    );
    assert_eq!(
        backend_b.hits.load(Ordering::SeqCst),
        0,
        "non-allowlisted backend must NOT have been reached from the non-root sandbox"
    );
}
