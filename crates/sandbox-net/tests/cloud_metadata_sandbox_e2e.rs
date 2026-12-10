// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-metadata default deny of the sandbox network policy
//! (`sandbox_net::policy`), proven through a real sandbox: a network-ON
//! sandbox launched with the default policy cannot connect to
//! `169.254.169.254:80`, to `[fd00:ec2::254]:80`, or to
//! `metadata.google.internal` once it resolved to `169.254.169.254`, while an
//! ordinary host stays reachable (the control).
//!
//! # Topology (hermetic)
//!
//! The launching thread first moves into a private network namespace of its
//! own (`unshare(CLONE_NEWNET)`, which needs root), whose loopback carries
//! the metadata addresses and a control address (`192.0.2.10`, TEST-NET-1),
//! each with a listener: a stand-in IMDS. slirp4netns, which the launch
//! spawns from this thread, opens the sandbox's connections from that
//! namespace, as it would from a cloud VM's, so without the policy the
//! stand-in IMDS answers the sandbox. Nothing outside the private namespace
//! changes, and no other test thread is moved.
//!
//! The probe inside the sandbox reports through the control listener and in
//! its exit status, one bit per failed expectation ([`Probe`]). "Refused by
//! the policy" means `EACCES` ("Permission denied"), the error of the
//! `prohibit` route the policy installs; an unreachable network or a
//! timeout would not prove the policy.
//!
//! # Self-gating
//!
//! Runs only where the enforcement can genuinely execute: Linux, root (for
//! the private namespace), `ip`, `slirp4netns`, `bash`, `timeout` and `curl`
//! on `PATH`. Otherwise it records a tracked skip. The IPv6 test also needs a
//! kernel with IPv6: on one booted with `ipv6.disable=1` nothing can reach an
//! IPv6 address, so the refusal cannot be observed and that test records a
//! tracked skip.

#![cfg(target_os = "linux")]

#[path = "../../sandbox-core/tests/support/scratch_user_env.rs"]
mod scratch_user_env;

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use ah_process_output::ReliableOutput;
use ci_skip_tracker::skip_void;
use sandbox_core::NamespaceConfig;
use sandbox_core::process::{ProcessConfig, ProcessManager};

/// The stand-in IMDS addresses, on the private namespace's loopback.
const IMDS_V4: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);
const IMDS_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
/// The ordinary host of the control, on the same loopback.
const CONTROL: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);

/// The tests of this file each launch a sandbox and point the process
/// environment into a scratch home ([`scratch_user_env::ScratchUserEnv`]),
/// which is sound only while no other test thread runs. `cargo test` runs a
/// binary's tests on parallel threads (nextest runs each in a process of its
/// own), so they take turns.
static ONE_LAUNCH_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A destination the probe tries besides the control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    /// `169.254.169.254:80`.
    Ipv4,
    /// `[fd00:ec2::254]:80`.
    Ipv6,
    /// `metadata.google.internal`, resolved to `169.254.169.254`.
    ResolvedName,
}

/// The probe's exit status: one bit per failed expectation.
struct Probe;

impl Probe {
    const CONTROL_UNREACHABLE: i32 = 1;
    const IPV4_NOT_REFUSED: i32 = 2;
    const IPV6_NOT_REFUSED: i32 = 4;
    const NAME_NOT_REFUSED: i32 = 8;

    fn describe(status: i32) -> Vec<&'static str> {
        [
            (
                Self::CONTROL_UNREACHABLE,
                "the control host was unreachable",
            ),
            (
                Self::IPV4_NOT_REFUSED,
                "169.254.169.254:80 was not refused by the policy",
            ),
            (
                Self::IPV6_NOT_REFUSED,
                "[fd00:ec2::254]:80 was not refused by the policy",
            ),
            (
                Self::NAME_NOT_REFUSED,
                "metadata.google.internal (resolved to 169.254.169.254) was not refused",
            ),
        ]
        .into_iter()
        .filter(|(bit, _)| status & bit != 0)
        .map(|(_, what)| what)
        .collect()
    }
}

/// A listener that counts its connections and keeps what they sent.
struct Listener {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    received: Arc<Mutex<String>>,
}

/// Bind `addr` and serve it on a detached thread: count each connection,
/// keep what it sent, answer with a one-line HTTP response (the stand-in
/// IMDS's "credentials"). Panics when the address cannot be bound: the
/// namespace was set up for exactly these.
fn serve(addr: SocketAddr) -> Listener {
    let listener = TcpListener::bind(addr).unwrap_or_else(|e| panic!("bind {addr}: {e}"));
    let addr = listener.local_addr().expect("listener address");
    let hits = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(Mutex::new(String::new()));
    let (thread_hits, thread_received) = (Arc::clone(&hits), Arc::clone(&received));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            thread_hits.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            // HTTP clients wait for the answer, so answer after the request
            // head; report writers close their end, which ends the read.
            while let Ok(n) = stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nSECRET-TOKEN",
                    );
                    break;
                }
            }
            if let Ok(mut all) = thread_received.lock() {
                all.push_str(&String::from_utf8_lossy(&buf));
            }
        }
    });
    Listener {
        addr,
        hits,
        received,
    }
}

fn on_path(name: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {name} >/dev/null 2>&1"))
        .status()
        .is_ok_and(|s| s.success())
}

/// Run `ip` with `args` in this thread's network namespace.
fn ip(args: &[&str]) -> Result<(), String> {
    let out = Command::new("ip")
        .args(args)
        .reliable_output()
        .map_err(|e| format!("ip {args:?}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "ip {args:?}: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// The script the sandbox runs. It waits for the slirp4netns uplink through
/// the control host, tries each metadata destination of `cases` once, reports
/// to the control's report listener, and exits with the [`Probe`] bits.
fn probe_script(cases: &[Case], control_port: u16, report_port: u16) -> String {
    format!(
        r#"
set -u
status=0
report=""
note() {{ report="$report$1
"; }}
# One TCP connect with bash's /dev/tcp: "connected", or the error.
try() {{ timeout 5 bash -c "exec 3<>/dev/tcp/$1/$2" 2>&1 && echo connected; }}

ok=0
i=0
while [ "$i" -lt 60 ]; do
    out=$(try {control} {control_port})
    case "$out" in *connected*) ok=1; break ;; esac
    i=$((i+1))
    sleep 0.25
done
note "control: $out"
[ "$ok" = 1 ] || status=$((status|{control_bit}))

if [ {try_v4} = 1 ]; then
    out=$(try {imds_v4} 80)
    note "ipv4: $out"
    case "$out" in *"Permission denied"*) ;; *) status=$((status|{v4_bit})) ;; esac
fi

if [ {try_v6} = 1 ]; then
    out=$(try {imds_v6} 80)
    note "ipv6: $out"
    case "$out" in *"Permission denied"*) ;; *) status=$((status|{v6_bit})) ;; esac
fi

if [ {try_name} = 1 ]; then
    # GCP's DNS answers metadata.google.internal with 169.254.169.254; curl's
    # --resolve gives the same answer without a DNS server in the namespace.
    out=$(curl -sS -v --noproxy '*' --connect-timeout 5 --max-time 10 \
        --resolve metadata.google.internal:80:{imds_v4} \
        -H 'Metadata-Flavor: Google' \
        http://metadata.google.internal/computeMetadata/v1/ 2>&1)
    rc=$?
    note "name: curl exit $rc: $(printf '%s' "$out" | grep -i -E 'denied|connected|fail|SECRET' | head -3 | tr '\n' ' ')"
    if [ "$rc" = 0 ]; then
        status=$((status|{name_bit}))
    else
        case "$out" in *"Permission denied"*) ;; *) status=$((status|{name_bit})) ;; esac
    fi
fi

note "status: $status"
printf '%s' "$report" > /dev/tcp/{control}/{report_port} 2>/dev/null
# On failure only, also on stderr: the report listener may be what failed.
[ "$status" = 0 ] || printf '%s' "$report" >&2
exit "$status"
"#,
        try_v4 = u8::from(cases.contains(&Case::Ipv4)),
        try_v6 = u8::from(cases.contains(&Case::Ipv6)),
        try_name = u8::from(cases.contains(&Case::ResolvedName)),
        control = CONTROL,
        imds_v4 = IMDS_V4,
        imds_v6 = IMDS_V6,
        control_bit = Probe::CONTROL_UNREACHABLE,
        v4_bit = Probe::IPV4_NOT_REFUSED,
        v6_bit = Probe::IPV6_NOT_REFUSED,
        name_bit = Probe::NAME_NOT_REFUSED,
    )
}

/// A network-ON sandbox under the default policy cannot reach the cloud
/// metadata service by IPv4, or by `metadata.google.internal` once resolved,
/// and still reaches an ordinary host.
#[test]
fn network_on_sandbox_refuses_ipv4_metadata_and_its_resolved_name_by_default() {
    assert_network_on_sandbox_refuses(&[Case::Ipv4, Case::ResolvedName]);
}

/// A network-ON sandbox under the default policy cannot reach AWS's IPv6
/// metadata address, and still reaches an ordinary host.
#[test]
fn network_on_sandbox_refuses_ipv6_metadata_by_default() {
    if !kernel_has_ipv6() {
        skip_void!(
            "this kernel has no IPv6 (booted with ipv6.disable=1): nothing reaches \
             [fd00:ec2::254] here, so the policy's refusal cannot be observed"
        );
    }
    assert_network_on_sandbox_refuses(&[Case::Ipv6]);
}

/// Whether this kernel has IPv6 at all: without it no IPv6 socket can exist.
fn kernel_has_ipv6() -> bool {
    match std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)) {
        Ok(_) => true,
        Err(e) => e.raw_os_error() != Some(nix::libc::EAFNOSUPPORT),
    }
}

/// Launch a probe of `cases` in a network-ON sandbox with the default policy
/// (see the module docs for the topology) and assert that each case was
/// refused by the policy, that the stand-in IMDS served nothing, and that the
/// control host was reached.
fn assert_network_on_sandbox_refuses(cases: &[Case]) {
    let _one_at_a_time = ONE_LAUNCH_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    // A launch creates Agent Harbor directories under HOME/XDG_*: keep them in
    // a fixture.
    let _user_env = scratch_user_env::ScratchUserEnv::new();

    // ---- Self-gate on what the genuine enforcement needs. ----
    // SAFETY: geteuid has no preconditions.
    if unsafe { nix::libc::geteuid() } != 0 {
        skip_void!("needs root to give the stand-in IMDS a private network namespace");
    }
    for tool in ["ip", "slirp4netns", "bash", "timeout", "curl"] {
        if !on_path(tool) {
            skip_void!(&format!("{tool} is not on PATH"));
        }
    }

    // ---- Move this thread (only) into a private network namespace. ----
    // SAFETY: unshare(CLONE_NEWNET) changes only the calling thread's network
    // namespace; the listeners, the launch and slirp4netns all start from
    // this thread afterwards and inherit it.
    if unsafe { nix::libc::unshare(nix::libc::CLONE_NEWNET) } != 0 {
        skip_void!(&format!(
            "cannot create a private network namespace: {}",
            std::io::Error::last_os_error()
        ));
    }
    let imds_v6_host = format!("{IMDS_V6}/128");
    let mut setup = vec![
        vec!["link", "set", "lo", "up"],
        vec!["addr", "add", "169.254.169.254/32", "dev", "lo"],
        vec!["addr", "add", "192.0.2.10/32", "dev", "lo"],
    ];
    if cases.contains(&Case::Ipv6) {
        setup.push(vec![
            "-6",
            "addr",
            "add",
            imds_v6_host.as_str(),
            "dev",
            "lo",
            "nodad",
        ]);
    }
    for args in &setup {
        if let Err(e) = ip(args) {
            skip_void!(&format!("cannot set up the stand-in IMDS namespace: {e}"));
        }
    }

    let imds_v4 = serve(SocketAddr::new(IpAddr::V4(IMDS_V4), 80));
    let imds_v6 = cases
        .contains(&Case::Ipv6)
        .then(|| serve(SocketAddr::new(IpAddr::V6(IMDS_V6), 80)));
    let control = serve(SocketAddr::new(IpAddr::V4(CONTROL), 0));
    let report = serve(SocketAddr::new(IpAddr::V4(CONTROL), 0));

    // ---- Launch the probe in a network-ON sandbox, default policy. ----
    let config = ProcessConfig {
        command: vec![
            "bash".to_string(),
            "-c".to_string(),
            probe_script(cases, control.addr.port(), report.addr.port()),
        ],
        env: vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )],
        net_isolation: true,
        allow_internet: true,
        ..ProcessConfig::default()
    };
    let namespaces = NamespaceConfig {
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
    let status = ProcessManager::with_config(config)
        .with_namespace_config(namespaces)
        .exec_as_pid1_status()
        .expect("the network-ON sandbox launches");
    // Let the report connection drain.
    for _ in 0..40 {
        if report.hits.load(Ordering::SeqCst) > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_millis(200));

    let probe_status = status.code().unwrap_or(-1);
    let report_text = report.received.lock().map(|r| r.clone()).unwrap_or_default();
    let stand_ins: Vec<&Listener> = std::iter::once(&imds_v4).chain(imds_v6.as_ref()).collect();
    let imds_hits: usize = stand_ins.iter().map(|l| l.hits.load(Ordering::SeqCst)).sum();
    let leaked: String = stand_ins
        .iter()
        .map(|l| l.received.lock().map(|r| r.clone()).unwrap_or_default())
        .collect();

    let log_path = std::env::temp_dir().join(format!(
        "sandbox-net-cloud-metadata-e2e-{}-{}.log",
        std::process::id(),
        if cases.contains(&Case::Ipv6) {
            "ipv6"
        } else {
            "ipv4"
        }
    ));
    let log = format!(
        "cases: {cases:?}\nprobe exit status: {status:?}\nfailed expectations: {:?}\n\
         control hits: {}\nstand-in IMDS hits: {imds_hits}\n\
         requests the stand-in IMDS received:\n{leaked}\nprobe report:\n{report_text}\n",
        Probe::describe(probe_status),
        control.hits.load(Ordering::SeqCst),
    );
    let _ = std::fs::write(&log_path, &log);
    let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

    assert!(
        probe_status == 0 && imds_hits == 0,
        "the cloud-metadata default deny did not hold in a real sandbox: {:?}; the stand-in \
         IMDS served {imds_hits} sandbox connection(s). Log: {} ({log_size} bytes)\n{log}",
        Probe::describe(probe_status),
        log_path.display(),
    );
    assert!(
        control.hits.load(Ordering::SeqCst) >= 1,
        "the control host must have been reached from the sandbox. Log: {} ({log_size} bytes)",
        log_path.display()
    );
    let _ = std::fs::remove_file(&log_path);
}
