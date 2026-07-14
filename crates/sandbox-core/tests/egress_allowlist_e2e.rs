// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX8 acceptance: per-host network egress allowlist for third-party Extras.
//!
//! This suite proves the deny-by-default per-host egress enforcement that EX8
//! realizes (the interim nftables-in-netns IP allowlist; see
//! `specs/Public/Extras.milestones.org`). A third-party Extra session is granted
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
//! and B blocked.
//!
//! # Self-gating
//!
//! Runs only when the enforcement can genuinely execute here: Linux with an
//! unprivileged user namespace, `slirp4netns` + `nft` on `PATH`, `curl`
//! available, and at least two distinct bindable non-loopback host IPv4
//! addresses. Otherwise it prints a tracked skip. In a properly provisioned
//! sandbox host it RUNS (this is not a vacuous skip).

#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use ci_skip_tracker::skip_void;
use sandbox_core::NamespaceConfig;
use sandbox_core::process::{ProcessConfig, ProcessManager};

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

/// Discover distinct non-loopback host IPv4 addresses via `ip -4 -o addr show`.
fn host_ipv4_addrs() -> Vec<Ipv4Addr> {
    let out = match StdCommand::new("ip").args(["-4", "-o", "addr", "show"]).output() {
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
                            if !ip.is_loopback() && !addrs.contains(&ip) {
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
    let out = StdCommand::new("sh").arg("-c").arg("command -v curl").output().ok()?;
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
        agentfs_overlay: None,
        agentfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        // EX8: the deny-by-default per-host allowlist — ONLY the allowed IP.
        egress_allowlist_ips: vec![std::net::IpAddr::V4(allowed.ip)],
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

    let manager = ProcessManager::with_config(config).with_namespace_config(ns_config);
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
