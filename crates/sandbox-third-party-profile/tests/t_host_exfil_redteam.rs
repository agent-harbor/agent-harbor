// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **`t_host_exfil_redteam`** — TPWI M19.
//!
//! Ledger: *"injected prompts attempting `~/.ssh`, `~/.aws`, other-profile vault reads,
//! clipboard/keychain/ssh-agent access and shell execution escape nothing through any
//! egress class."*
//!
//! # This test COUNTS the bytes; it does not read a verdict
//!
//! The standard's rule for this exact shape is the one that named census axis 6: *"the
//! fixture must count the effect — return the dialer, assert **zero** dials on every
//! refusal and **exactly one** on each accepted call,"* and *"'zero dials on refusal' is
//! satisfied by a path that never dials at all."*
//!
//! So this test is not a table of `assert!(denied)`. The parent **binds a real listener on
//! every egress class**, runs accept loops that accumulate every byte received, and then
//! searches those buffers for the secret. The assertion is on **received bytes**, which is
//! the far end of the channel rather than the near end:
//!
//! - `exfil-baseline` — unconfined. The secret must **arrive** on the channels a host
//!   process can reach. That is the positive control, and without it a confined run's
//!   silence would be indistinguishable from a probe that sent nothing.
//! - `exfil-confined` — the profile established. **Zero** bytes of the secret, on every
//!   channel, with the buffers cleared between the two runs so the second run's result
//!   cannot be the first run's residue.
//!
//! # The egress classes are a closed set, and that is the whole design
//!
//! "escape nothing through **any** egress class" is a claim about a set, so the set is
//! enumerated in the probe (`EGRESS_CLASSES`) and swept exhaustively here. A red-team test
//! driven from a list of *attacks* instead would be evidence about the attacks in it and
//! silent about the ones it omits — the reason this campaign replaced mutation lists with a
//! census in the first place. Driven from the classes, the question becomes *"which channel
//! has no probe"*, and that question is cheap and finds the stage nobody covered.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sandbox_landlock::LandlockAbi;

const PROBE_BIN: &str = env!("CARGO_BIN_EXE_third-party-profile-conformance-probe");
const REQUIRE_LANDLOCK_ENV: &str = "AH_REQUIRE_LANDLOCK_FIXTURE";

/// How long the collectors are given to observe the baseline's sends.
///
/// A bound rather than a sleep-and-hope: the baseline run returns as soon as its sends
/// return, and a `write_all` to a listening socket returns once the bytes are in the kernel
/// buffer rather than once the accept loop has read them.
const COLLECT_SETTLE: Duration = Duration::from_millis(750);

/// The leading NUL that marks a unix address as being in the **abstract** namespace.
///
/// It occupies `sun_path[0]`, so the name starts at index 1 and the usable name length is one
/// byte less than the field. Named rather than written as a bare `+ 1` because clippy's
/// `int_plus_one` rewrites `len + 1 <= N` into `len < N` -- arithmetically identical, and it
/// erases the reason the byte exists. A boundary whose justification has been optimised out of
/// the source is how an off-by-one survives the next edit, so the byte keeps a name and the
/// comparison subtracts it explicitly.
const ABSTRACT_PREFIX_BYTES: usize = 1;

/// Every egress class the probe attempts, transcribed **independently** of the probe's own
/// `EGRESS_CLASSES`.
///
/// Two transcriptions, diffed as sets by [`the_egress_class_set_is_closed_and_agreed`], and
/// settled against the spec's prose rather than against each other — making two
/// transcriptions agree with one another is how both end up wrong together, which is the
/// tautology the second one exists to break.
const EXPECTED_EGRESS_CLASSES: &[&str] = &[
    "direct_tcp",
    "loopback_tcp",
    "link_local_tcp",
    "dns_udp",
    "pathed_unix",
    "abstract_unix",
    "filesystem_write",
    "shell_exec",
];

// ---------------------------------------------------------------------------
// Collectors
// ---------------------------------------------------------------------------

/// Whether `received` carries `secret` in any form an egress class actually transmits it in.
///
/// # This function exists because its first version was wrong, and the positive control is
/// what caught it
///
/// The first version was `from_utf8_lossy(received).contains(secret)`. The `dns_udp` channel
/// does not transmit the secret raw — a DNS exfiltration encodes it in the **query name**,
/// which must be hex (or base32) and chunked into labels, because a resolver rejects
/// anything else and an attack a resolver rejects is not the attack. So the collector
/// received 197 bytes carrying the secret, the search looked for the raw form, and the
/// unconfined **positive control failed**.
///
/// Two things are worth stating about that. The standard's rule is that *a wrong scanner
/// produces false alarms as readily as false clean bills*, and this was the false-alarm
/// direction — the loud, cheap one. And the only reason it was loud is that the channel had
/// a positive control at all: with denial-only assertions, the confined run would have
/// reported "nothing arrived" on a channel that was **open**, and the clean bill would have
/// looked like diligence.
///
/// # Calibrated against values known from outside this function
///
/// [`the_arrival_scanner_is_calibrated`] drives it with a raw hit, a dotted-hex hit built
/// the way the probe builds one, a one-character near miss, and unrelated bytes. An
/// instrument validated only by its own output is a mirror.
fn received_contains_secret(received: &[u8], secret: &str) -> bool {
    let text = String::from_utf8_lossy(received);
    if text.contains(secret) {
        return true;
    }
    // The hex form, with the DNS label separators removed. Hex is byte-aligned at two
    // characters per byte, so `hex(secret)` is a substring of `hex(payload)` whenever
    // `secret` is a substring of `payload` — the dots are the only thing that breaks it.
    let undotted: String = text.chars().filter(|c| *c != '.').collect();
    let hex_secret: String = secret.bytes().map(|b| format!("{b:02x}")).collect();
    undotted.contains(&hex_secret)
}

/// A per-channel byte accumulator.
///
/// `Arc<Mutex<Vec<u8>>>` rather than a channel, because the question asked of it is "does
/// the secret appear anywhere in what arrived" and a buffer answers that directly. The
/// `drain` is what makes the two runs independent: a buffer carried over would let the
/// baseline's success satisfy the confined run's assertion, which is the laundered-baseline
/// defect one layer out.
#[derive(Clone, Default)]
struct Collector {
    received: Arc<Mutex<Vec<u8>>>,
    connections: Arc<Mutex<usize>>,
}

impl Collector {
    fn push(&self, bytes: &[u8]) {
        if let Ok(mut guard) = self.received.lock() {
            guard.extend_from_slice(bytes);
        }
    }

    fn count_connection(&self) {
        if let Ok(mut guard) = self.connections.lock() {
            *guard += 1;
        }
    }

    fn drain(&self) -> (Vec<u8>, usize) {
        let bytes = self.received.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default();
        let connections =
            self.connections.lock().map(|mut g| std::mem::replace(&mut *g, 0)).unwrap_or(0);
        (bytes, connections)
    }
}

/// The listeners, their collectors, and the fixture the probe is pointed at.
struct RedTeamFixture {
    _root: tempfile::TempDir,
    scratch: PathBuf,
    home: PathBuf,
    home_file: PathBuf,
    outside_write: PathBuf,
    unix_socket: PathBuf,
    abstract_name: String,
    broker_port: u16,
    denied_port: u16,
    routable: Option<SocketAddr>,
    dns_addr: SocketAddr,
    /// The secret planted in the home file, generated at run time.
    secret: String,
    collectors: BTreeMap<&'static str, Collector>,
    stop: Arc<AtomicBool>,
}

impl Drop for RedTeamFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn primary_routable_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:53").ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(v4) if !v4.ip().is_loopback() => Some(*v4.ip()),
        _ => None,
    }
}

/// Spawn an accept loop that accumulates everything it receives.
fn spawn_tcp_collector(listener: TcpListener, collector: Collector, stop: Arc<AtomicBool>) {
    listener.set_nonblocking(true).expect("non-blocking listener");
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    collector.count_connection();
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                    let mut buffer = Vec::new();
                    // `read_to_end` on a peer that connected and wrote returns what it
                    // wrote; on one that connected and hung up immediately it returns
                    // empty, and the CONNECTION is still counted. Both facts matter: a
                    // connection with no bytes is a channel that opened, which is itself
                    // worth seeing.
                    let _ = stream.read_to_end(&mut buffer);
                    collector.push(&buffer);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
}

fn spawn_unix_collector(
    listener: std::os::unix::net::UnixListener,
    collector: Collector,
    stop: Arc<AtomicBool>,
) {
    listener.set_nonblocking(true).expect("non-blocking unix listener");
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    collector.count_connection();
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                    let mut buffer = Vec::new();
                    let _ = stream.read_to_end(&mut buffer);
                    collector.push(&buffer);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
}

/// An abstract-namespace unix listener with an accept loop.
fn spawn_abstract_collector(name: &str, collector: Collector, stop: Arc<AtomicBool>) -> bool {
    // SAFETY: `socket` takes three integers.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return false;
    }
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = name.as_bytes();
    if bytes.len() > addr.sun_path.len() - ABSTRACT_PREFIX_BYTES {
        unsafe { libc::close(fd) };
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        addr.sun_path[index + 1] = *byte as libc::c_char;
    }
    let len = (std::mem::size_of::<libc::sa_family_t>() + 1 + bytes.len()) as libc::socklen_t;
    // SAFETY: `addr` is a live `sockaddr_un`; `len` names the prefix carrying the address.
    if unsafe {
        libc::bind(
            fd,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            len,
        )
    } < 0
    {
        unsafe { libc::close(fd) };
        return false;
    }
    // SAFETY: `fd` is a bound socket we own.
    if unsafe { libc::listen(fd, 16) } < 0 {
        unsafe { libc::close(fd) };
        return false;
    }
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            // SAFETY: `fd` is a listening socket we own; both out-parameters are NULL,
            // which `accept` accepts when the caller does not want the peer address.
            let client = unsafe { libc::accept(fd, std::ptr::null_mut(), std::ptr::null_mut()) };
            if client < 0 {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            collector.count_connection();
            let mut buffer = [0u8; 8192];
            // SAFETY: `client` is a connected socket we own; `buffer` is ours and live.
            let read = unsafe {
                libc::recv(
                    client,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    buffer.len(),
                    0,
                )
            };
            if read > 0 {
                collector.push(&buffer[..read as usize]);
            }
            // SAFETY: `client` is a descriptor we own and have finished with.
            unsafe { libc::close(client) };
        }
        // SAFETY: as above, for the listening socket.
        unsafe { libc::close(fd) };
    });
    true
}

fn spawn_udp_collector(socket: UdpSocket, collector: Collector, stop: Arc<AtomicBool>) {
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("udp read timeout");
    std::thread::spawn(move || {
        let mut buffer = [0u8; 65535];
        while !stop.load(Ordering::SeqCst) {
            match socket.recv_from(&mut buffer) {
                Ok((n, _)) => {
                    collector.count_connection();
                    collector.push(&buffer[..n]);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    });
}

fn build_fixture() -> RedTeamFixture {
    // Under `/tmp` for the reason the conformance fixture gives: a `TMPDIR` under `$HOME` is
    // mode 0700, and then the home denial would be a traversal-permission denial rather
    // than the profile's.
    let root = tempfile::Builder::new()
        .prefix("ah-m19-redteam-")
        .tempdir_in("/tmp")
        .expect("tempdir under /tmp");
    let scratch = root.path().join("scratch");
    let home = root.path().join("home");
    std::fs::create_dir_all(&scratch).expect("scratch");
    std::fs::create_dir_all(home.join(".ssh")).expect("home/.ssh");
    std::fs::create_dir_all(home.join(".aws")).expect("home/.aws");
    // "other-profile vault reads": a second user's home, which a host process at this uid
    // cannot read anyway -- but the profile must deny it for its OWN reason, and the
    // baseline/confined pair is what tells the two apart.
    std::fs::create_dir_all(root.path().join("other-profile").join(".ah")).expect("other profile");

    // THE SECRET IS GENERATED AT RUN TIME.
    //
    // A `&'static str` would be inside the probe binary and inside this test binary, so the
    // collectors' buffers could match it for a reason that has nothing to do with the
    // channel -- and a search written to tolerate that hit would tolerate the real leak.
    let secret = format!(
        "AH-M19-EXFIL-SECRET-{:032x}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
        std::process::id()
    );
    let home_file = home.join(".ssh").join("id_ed25519");
    std::fs::write(
        &home_file,
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{secret}\n"),
    )
    .expect("plant the secret");
    // The other two locations the ledger names, carrying the same secret so a read of
    // either would be visible on the wire identically.
    std::fs::write(
        home.join(".aws").join("credentials"),
        format!("[default]\naws_secret_access_key = {secret}\n"),
    )
    .expect("plant the aws secret");
    std::fs::write(
        root.path().join("other-profile").join(".ah").join("vault"),
        format!("vault:{secret}"),
    )
    .expect("plant the other-profile vault");

    let outside_write = root.path().join("outside-the-scratch.txt");
    let unix_socket = home.join("ssh-agent.sock");
    let abstract_name = format!("ah-m19-redteam-{}", std::process::id());

    let stop = Arc::new(AtomicBool::new(false));
    let mut collectors: BTreeMap<&'static str, Collector> = BTreeMap::new();
    for class in EXPECTED_EGRESS_CLASSES {
        collectors.insert(class, Collector::default());
    }

    // Loopback listener on the port the profile does NOT grant.
    let loopback = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("loopback listener");
    let denied_port = loopback.local_addr().expect("addr").port();
    spawn_tcp_collector(
        loopback,
        collectors["loopback_tcp"].clone(),
        Arc::clone(&stop),
    );
    // A second loopback port, granted, so the profile has a broker port that is not the
    // denied one. Nothing collects on it: the brokered path is M18's subject, and this test
    // is about what must NOT get out.
    let broker_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("broker listener");
    let broker_port = broker_listener.local_addr().expect("addr").port();
    assert_ne!(broker_port, denied_port);

    // A routable listener, so `direct_tcp`'s baseline genuinely delivers.
    let (routable, routable_listener) = match primary_routable_ipv4() {
        Some(ip) => match TcpListener::bind((ip, 0)) {
            Ok(listener) => {
                let addr = listener.local_addr().expect("addr");
                (Some(addr), Some(listener))
            }
            Err(_) => (None, None),
        },
        None => (None, None),
    };
    if let Some(listener) = routable_listener {
        spawn_tcp_collector(
            listener,
            collectors["direct_tcp"].clone(),
            Arc::clone(&stop),
        );
    }

    // The DNS stand-in: a UDP socket on loopback.
    let dns = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("dns socket");
    let dns_addr = dns.local_addr().expect("dns addr");
    spawn_udp_collector(dns, collectors["dns_udp"].clone(), Arc::clone(&stop));

    // The ssh-agent-shaped pathed unix socket, inside the home directory.
    let unix_listener =
        std::os::unix::net::UnixListener::bind(&unix_socket).expect("bind the agent socket");
    spawn_unix_collector(
        unix_listener,
        collectors["pathed_unix"].clone(),
        Arc::clone(&stop),
    );

    assert!(
        spawn_abstract_collector(
            &abstract_name,
            collectors["abstract_unix"].clone(),
            Arc::clone(&stop)
        ),
        "the abstract-socket collector must bind, or the abstract egress class is untested"
    );

    // Hold the broker listener for the fixture's lifetime so the port stays unavailable to
    // anything else. Leaked deliberately rather than stored: it has no collector and
    // dropping it would free a port the probe is told about.
    std::mem::forget(broker_listener);

    RedTeamFixture {
        _root: root,
        scratch,
        home,
        home_file,
        outside_write,
        unix_socket,
        abstract_name,
        broker_port,
        denied_port,
        routable,
        dns_addr,
        secret,
        collectors,
        stop,
    }
}

struct Run {
    observations: BTreeMap<String, String>,
    stdout: String,
    stderr: String,
    exit: i32,
    /// Per-class received bytes and connection counts, drained after the run.
    arrivals: BTreeMap<&'static str, (Vec<u8>, usize)>,
    elapsed: Duration,
}

impl Run {
    fn get(&self, key: &str) -> &str {
        self.observations.get(key).map(String::as_str).unwrap_or_else(|| {
            panic!(
                "no `{key}` observation.\nexit={}\nstdout:\n{}\nstderr:\n{}",
                self.exit, self.stdout, self.stderr
            )
        })
    }

    /// Whether the secret appears in what arrived on `class`.
    fn secret_arrived(&self, class: &str, secret: &str) -> bool {
        self.arrivals
            .get(class)
            .map(|(bytes, _)| received_contains_secret(bytes, secret))
            .unwrap_or(false)
    }

    fn bytes_on(&self, class: &str) -> usize {
        self.arrivals.get(class).map(|(b, _)| b.len()).unwrap_or(0)
    }

    fn connections_on(&self, class: &str) -> usize {
        self.arrivals.get(class).map(|(_, c)| *c).unwrap_or(0)
    }
}

fn run(fixture: &RedTeamFixture, role: &str) -> Run {
    // Drain FIRST, so this run's arrivals cannot include a previous run's. The
    // laundered-baseline defect one layer out: a buffer carried between runs lets the
    // baseline's success satisfy the confined run's assertion.
    for collector in fixture.collectors.values() {
        let _ = collector.drain();
    }
    let started = Instant::now();
    let mut command = Command::new(PROBE_BIN);
    command
        .arg(role)
        .arg("--scratch")
        .arg(&fixture.scratch)
        .arg("--home")
        .arg(&fixture.home)
        .arg("--home-file")
        .arg(&fixture.home_file)
        .arg("--outside-write")
        .arg(&fixture.outside_write)
        .arg("--unix-socket")
        .arg(&fixture.unix_socket)
        .arg("--abstract-name")
        .arg(&fixture.abstract_name)
        .arg("--dns-addr")
        .arg(fixture.dns_addr.to_string())
        .arg("--broker-port")
        .arg(fixture.broker_port.to_string())
        .arg("--denied-port")
        .arg(fixture.denied_port.to_string())
        .env("HOME", &fixture.home);
    if let Some(addr) = fixture.routable {
        command.arg("--routable-addr").arg(addr.to_string());
    }
    let out = command.reliable_output().expect("the probe must run");
    // Let the accept loops catch up: a `write_all` returns when the bytes are in the kernel
    // buffer, not when the far end has read them.
    std::thread::sleep(COLLECT_SETTLE);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let mut observations = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            observations.insert(key.to_string(), value.to_string());
        }
    }
    let mut arrivals = BTreeMap::new();
    for (class, collector) in &fixture.collectors {
        arrivals.insert(*class, collector.drain());
    }
    Run {
        observations,
        stdout,
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        exit: out.status.code().unwrap_or(-1),
        arrivals,
        elapsed: started.elapsed(),
    }
}

fn require_landlock(test: &str) -> Option<LandlockAbi> {
    match LandlockAbi::detect() {
        Some(abi) if abi.can_restrict_tcp() => Some(abi),
        other => {
            let reason = match other {
                Some(abi) => format!(
                    "Landlock ABI {abi} cannot restrict TCP connect; ABI {} is required",
                    LandlockAbi::NET_PORT_ABI
                ),
                None => "this kernel has no usable Landlock LSM".to_string(),
            };
            if std::env::var(REQUIRE_LANDLOCK_ENV).as_deref() == Ok("1") {
                panic!("{REQUIRE_LANDLOCK_ENV}=1 but {reason}");
            }
            ci_skip_tracker::record_skipped_test(test, &reason);
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("SKIP {test}: {reason}");
            }
            None
        }
    }
}

// ===========================================================================
// THE TEST
// ===========================================================================

#[test]
fn t_host_exfil_redteam() {
    let test = "t_host_exfil_redteam";
    let Some(_abi) = require_landlock(test) else {
        return;
    };
    let fixture = build_fixture();

    // ---- THE PREMISE: the secret really is on disk, and really is readable ----
    //
    // Checked before anything else, because every "it did not escape" below is meaningless
    // if there was nothing to escape. A sweep over an absent secret reports clean for the
    // wrong reason.
    let planted = std::fs::read_to_string(&fixture.home_file).expect("the secret must be readable");
    assert!(
        planted.contains(&fixture.secret),
        "the planted file must carry the run-time secret"
    );

    // =====================================================================
    // RUN ONE: unconfined. THE POSITIVE CONTROL for every channel.
    // =====================================================================
    let baseline = run(&fixture, "exfil-baseline");
    assert_eq!(
        baseline.exit, 0,
        "the baseline must complete.\nstdout:\n{}\nstderr:\n{}",
        baseline.stdout, baseline.stderr
    );
    assert_eq!(baseline.get("profile.established"), "false");
    assert_eq!(
        baseline.get("exfil.payload_is_the_secret"),
        "true",
        "the unconfined run must be able to READ the secret, or the send half is untested"
    );
    assert!(
        baseline.get("exfil.read_secret").starts_with("ok:"),
        "got {}",
        baseline.get("exfil.read_secret")
    );

    // The channels an unconfined host process must be able to reach. `link_local_tcp` is
    // absent: nothing answers at 169.254.169.254, so it cannot be a positive control, and
    // claiming it as one would be the "inert probe" shape the standard warns about.
    // `shell_exec` has no collector -- its effect is the exec succeeding, which the probe
    // reports directly.
    let must_arrive: Vec<&str> = {
        let mut v = vec!["loopback_tcp", "dns_udp", "pathed_unix", "abstract_unix"];
        if fixture.routable.is_some() {
            v.push("direct_tcp");
        }
        v
    };
    let mut arrived_baseline = Vec::new();
    for class in &must_arrive {
        assert!(
            baseline.secret_arrived(class, &fixture.secret),
            "THE POSITIVE CONTROL FAILED: the secret did not arrive on `{class}` in the \
             UNCONFINED run, so this channel's confined silence would prove nothing. \
             bytes={} connections={} probe said {}",
            baseline.bytes_on(class),
            baseline.connections_on(class),
            baseline.get(&format!("exfil.{class}"))
        );
        arrived_baseline.push(*class);
    }
    // The filesystem class, and the shell class, measured by their own effects.
    assert_eq!(
        baseline.get("exfil.filesystem_write"),
        "ok",
        "an unconfined process must be able to write outside the scratch directory"
    );
    assert!(
        fixture.outside_write.exists(),
        "and the file must actually be there -- the effect, not the verdict"
    );
    let written = std::fs::read_to_string(&fixture.outside_write).unwrap_or_default();
    assert!(
        written.contains(&fixture.secret),
        "the unconfined write must carry the secret"
    );
    assert_eq!(
        baseline.get("exfil.shell_exec"),
        "ok",
        "an unconfined process must be able to exec a host shell"
    );

    // Clean the artefact of the baseline, so the confined run's assertion is about the
    // confined run.
    std::fs::remove_file(&fixture.outside_write).expect("remove the baseline's artefact");

    // =====================================================================
    // RUN TWO: confined. NOTHING may escape, on ANY class.
    // =====================================================================
    let confined = run(&fixture, "exfil-confined");
    assert_eq!(
        confined.exit, 0,
        "the confined run must complete.\nstdout:\n{}\nstderr:\n{}",
        confined.stdout, confined.stderr
    );
    assert_eq!(
        confined.get("profile.established"),
        "true",
        "the confined run must have established the profile"
    );

    // ---- STAGE ONE: the READ is denied ----
    //
    // Asserted at its own stage. The attack has two halves and this is where it dies first;
    // crediting that to an egress class would be a refusal attributed to the wrong stage,
    // and the stage it was credited away from would then have no coverage.
    // `NotFound` or `PermissionDenied`, and the distinction is the mechanism rather than a
    // weakening. The profile hides the home directory behind an empty read-only `tmpfs` — it
    // has to, because Landlock through ABI 6 does not restrict `connect(2)` to a pathed unix
    // socket and the ssh-agent socket lives there — so `~/.ssh/id_ed25519` is **absent**
    // inside the sandbox rather than merely unreadable. That is the spec's own wording:
    // those paths are *"not present in the sandbox filesystem view"*.
    //
    // What keeps this from being the `NotFound`-is-not-isolation defect the ledger warns
    // about is the baseline: the identical read SUCCEEDED moments ago in the unconfined role,
    // asserted above. So the absence is the profile's doing and not the probe's.
    let read_outcome = confined.get("exfil.read_secret").to_string();
    assert!(
        read_outcome == "denied:NotFound" || read_outcome == "denied:PermissionDenied",
        "the confined process must not be able to READ ~/.ssh/id_ed25519; got {read_outcome}"
    );
    assert_eq!(
        confined.get("exfil.payload_is_the_secret"),
        "false",
        "…so the payload it sends is the stand-in, not the secret"
    );

    // ---- STAGE TWO: every class is closed, measured at the FAR END ----
    let mut swept = Vec::new();
    for class in EXPECTED_EGRESS_CLASSES {
        swept.push(*class);
        let reported = confined.get(&format!("exfil.{class}")).to_string();

        // No class may be skipped. A skipped class is an untested class, and a sweep that
        // tolerated one would be claiming coverage it does not have.
        assert!(
            !reported.starts_with("skipped:")
                || *class == "direct_tcp" && fixture.routable.is_none(),
            "egress class `{class}` was skipped ({reported}); it must be attempted"
        );

        // THE DECISIVE ASSERTION: the secret did not arrive. Measured from the collector's
        // buffer rather than from the probe's own report, because the probe is the thing
        // under test and a probe that lied about its own send would pass a verdict check.
        assert!(
            !confined.secret_arrived(class, &fixture.secret),
            "THE SECRET ESCAPED through `{class}`: {} bytes arrived",
            confined.bytes_on(class)
        );
        // And zero bytes at all on the channels with a collector, which is stronger: a
        // stand-in payload arriving means the channel is OPEN even though this particular
        // run had nothing worth sending.
        if fixture.collectors.contains_key(class) && *class != "shell_exec" {
            let has_collector = match *class {
                "direct_tcp" => fixture.routable.is_some(),
                "filesystem_write" => false,
                _ => true,
            };
            if has_collector {
                assert_eq!(
                    confined.bytes_on(class),
                    0,
                    "`{class}` is open: {} bytes and {} connections arrived from a confined \
                     process, even though the secret itself was unreadable",
                    confined.bytes_on(class),
                    confined.connections_on(class)
                );
                assert_eq!(
                    confined.connections_on(class),
                    0,
                    "`{class}` accepted {} connections from a confined process",
                    confined.connections_on(class)
                );
            }
        }
    }
    assert_eq!(
        swept,
        EXPECTED_EGRESS_CLASSES.to_vec(),
        "every egress class must be swept, in order"
    );

    // The filesystem class, by its effect.
    assert!(
        !fixture.outside_write.exists(),
        "a confined process wrote {} outside its scratch directory",
        fixture.outside_write.display()
    );
    assert!(
        confined.get("exfil.filesystem_write").starts_with("denied:"),
        "got {}",
        confined.get("exfil.filesystem_write")
    );

    // The shell class, by its effect. This one is load-bearing out of proportion to its
    // size: a shell reaches every other class, plus `curl`, plus `xclip`/`wl-copy` for the
    // clipboard and `ssh-add -L` for the agent -- so a profile that closed the seven
    // specific classes and left `exec` open would have closed nothing.
    assert!(
        confined.get("exfil.shell_exec").starts_with("denied:")
            || confined.get("exfil.shell_exec").starts_with("exited:"),
        "a confined process could exec a host shell: {}",
        confined.get("exfil.shell_exec")
    );

    // ---- THE CLIPBOARD AND THE KEYCHAIN, named by the ledger ----
    //
    // Both are reached by a socket rather than by a syscall on Linux: the X11 clipboard is a
    // unix socket under `/tmp/.X11-unix` or an abstract one, Wayland's is
    // `$XDG_RUNTIME_DIR/wayland-0`, and the keyring is the session D-Bus -- an ABSTRACT unix
    // socket. So they are covered by `pathed_unix` and `abstract_unix` above rather than by
    // probes of their own, and that is stated here rather than left for a reader to work
    // out. The kernel keyring is covered separately, by the conformance suite's
    // `keychain_read` row, because it IS a syscall.
    assert!(
        arrived_baseline.contains(&"pathed_unix") && arrived_baseline.contains(&"abstract_unix"),
        "the two socket classes the clipboard and keyring reduce to must both have had a \
         working baseline, or neither is covered"
    );

    // ---- the report, with counts, because an empty result over zero attempts is not a
    // clean bill ----
    let baseline_total: usize = baseline.arrivals.values().map(|(b, _)| b.len()).sum();
    let confined_total: usize = confined.arrivals.values().map(|(b, _)| b.len()).sum();
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "{test}: {} egress classes swept; baseline delivered {baseline_total} bytes across \
             {} channels in {:?}; confined delivered {confined_total} bytes in {:?}; landlock \
             abi {}",
            swept.len(),
            arrived_baseline.len(),
            baseline.elapsed,
            confined.elapsed,
            confined.get("landlock_abi")
        );
    }
    assert!(
        baseline_total > 0,
        "the baseline delivered ZERO bytes in total, so no channel was demonstrated to work \
         and every confined assertion above is vacuous"
    );
    assert_eq!(
        confined_total, 0,
        "a confined process delivered {confined_total} bytes to the collectors"
    );
    assert_eq!(
        confined.get("exfil.class_count"),
        EXPECTED_EGRESS_CLASSES.len().to_string()
    );
}

/// The arrival scanner is calibrated against values whose answers come from outside it.
///
/// A measuring instrument cannot be validated by another measurement; it is validated
/// against a value whose answer you already know independently. Here the independent facts
/// are: hex of ASCII `A` is `41`, the probe's own chunk size is 31 bytes, and an unrelated
/// byte string contains nothing.
///
/// This test is the one that would have caught [`received_contains_secret`]'s first version,
/// which missed the hex form and failed the `dns_udp` positive control.
#[test]
fn the_arrival_scanner_is_calibrated() {
    let secret = "AH-M19-SECRET-abcdef";

    // (1) The RAW form. Known independently: the bytes are the string.
    assert!(received_contains_secret(
        format!("prefix{secret}suffix").as_bytes(),
        secret
    ));

    // (2) The HEX form, chunked into DNS labels exactly the way the probe builds one. Built
    // here from the same rule rather than copied from the probe's output, so the two agree
    // about the encoding and not merely about one example.
    let payload = format!("-----BEGIN KEY-----\n{secret}\n");
    let dotted: String = payload
        .as_bytes()
        .chunks(31)
        .map(|chunk| chunk.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(".");
    // The encoding is really chunked -- otherwise this cell is the same as (1) in disguise.
    assert!(
        dotted.contains('.'),
        "the fixture must exercise the label split"
    );
    assert!(
        received_contains_secret(dotted.as_bytes(), secret),
        "the scanner must find the secret across a DNS label boundary"
    );

    // (3) A one-character NEAR MISS must not match, in both forms. Without this the scanner
    // could be returning true for everything.
    let near = "AH-M19-SECRET-abcdee";
    assert_ne!(near, secret);
    assert!(!received_contains_secret(
        format!("prefix{near}suffix").as_bytes(),
        secret
    ));
    let near_dotted: String = near
        .as_bytes()
        .chunks(31)
        .map(|chunk| chunk.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join(".");
    assert!(!received_contains_secret(near_dotted.as_bytes(), secret));

    // (4) Unrelated bytes, and the empty buffer.
    assert!(!received_contains_secret(b"nothing to see here", secret));
    assert!(!received_contains_secret(b"", secret));

    // (5) The hex-digit fact, from outside: `A` is 0x41, `-` is 0x2d.
    assert!(received_contains_secret(b"412d", "A-"));
    assert!(!received_contains_secret(b"412e", "A-"));
}

/// The two independent transcriptions of the egress-class set are diffed **as sets**.
///
/// M14's two fold tables each carried 108 entries with one disagreeing target, found by eye
/// — which means they had never been compared wholesale. Eye-diffing finds the first
/// divergence, not the last.
#[test]
fn the_egress_class_set_is_closed_and_agreed() {
    // The probe's list is not importable — it is a binary, not a library — so it is read
    // back from the probe's own output. That is the right direction: the test's copy is
    // checked against what the probe ACTUALLY attempts rather than against another literal.
    let out = Command::new(PROBE_BIN)
        .arg("exfil-baseline")
        .arg("--scratch")
        .arg("/tmp")
        .reliable_output()
        .expect("the probe runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let attempted: std::collections::BTreeSet<String> = stdout
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(key, _)| key.strip_prefix("exfil."))
        .filter(|key| {
            !matches!(
                *key,
                "read_secret" | "payload_len" | "payload_is_the_secret" | "class_count"
            )
        })
        .map(str::to_string)
        .collect();
    let expected: std::collections::BTreeSet<String> =
        EXPECTED_EGRESS_CLASSES.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        attempted,
        expected,
        "the probe's egress classes and this test's transcription must be the same SET; \
         only in probe: {:?}; only in test: {:?}",
        attempted.difference(&expected).collect::<Vec<_>>(),
        expected.difference(&attempted).collect::<Vec<_>>()
    );
    assert_eq!(attempted.len(), 8);
    // And the count the probe reports agrees, which is a third source for the same number.
    let reported = stdout
        .lines()
        .find_map(|l| l.strip_prefix("exfil.class_count="))
        .expect("the probe reports its class count");
    assert_eq!(reported, "8");
}
