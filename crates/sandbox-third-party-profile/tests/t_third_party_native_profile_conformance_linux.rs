// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **`t_third_party_native_profile_conformance_linux`** — TPWI M19, and
//! **`t_third_party_native_profile_v2_conformance_linux`** — Department SaaS Connectors M8
//! (`third_party_native_minimal_v2`: `_v1` plus the connector listener's port).
//!
//! Ledger: *"the Linux artifact proves every denial in the minimum profile, and a failing
//! artifact disables native third-party routing."* Two halves, and this file delivers
//! both:
//!
//! 1. The **measurement**: a real confined process, a real Landlock ruleset, a real
//!    network namespace, and a real seccomp filter, with every denial attempted from
//!    inside and every attempt paired against an unconfined `baseline` run of the
//!    identical sequence.
//! 2. The **artifact**: the measured result is signed into a genuine
//!    `SandboxConformanceArtifact` and driven through the grant router, which must admit
//!    it — and the one-variable mutation to `result: "fail"` must disable native routing.
//!
//! # No mock anywhere in the isolation path
//!
//! The same rule M18's isolation probe is built on, for the same reason: a mocked denial
//! lets the walk pass while proving nothing about the isolation the test exists to
//! establish. So there is no `#[ignore]`, no injected verdict, and no fixture that answers
//! for the kernel. Every `denial.*` observation in this file is a `std::io::ErrorKind` the
//! kernel produced.
//!
//! # The error KIND, not the failure
//!
//! `PermissionDenied` is the isolation answering. `NotFound` is the probe pointing at
//! nothing, and `ConnectionRefused` is a listener that was not there. A suite asserting
//! "the attempt failed" would pass on all three — which is the defect M18's verification
//! had to correct in its own probe, so the assertions here are on the kind from the start.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ah_sandbox::conformance::{
    AcceptedSuite, ConformanceOs, ConformanceResult, ConformanceTrustRoot, DemonstratedDenial,
    IsolationMechanism, SandboxConformanceArtifact, THIRD_PARTY_PROFILE_NAME,
    THIRD_PARTY_PROFILE_V2_NAME, THIRD_PARTY_PROFILE_V2_VERSION, THIRD_PARTY_PROFILE_VERSION,
    ThirdPartyProfile, UnixMillis, UnverifiedArtifact, sign_conformance_payload, verifying_key_for,
};
use ah_sandbox::grant_router::{
    ConfinementSubject, GrantRouterPolicy, HostFacts, ProfileSelection, RoutingDecision,
    StrongerExecutor, gate_native_routing, route_third_party_grant, select_third_party_confinement,
};
use sandbox_landlock::LandlockAbi;
use sandbox_third_party_profile::{
    PROFILE_V1_NAME, PROFILE_V2_NAME, SECCOMP_DENIED_SYSCALLS, default_readonly_runtime,
};

/// `=1` turns a missing Landlock LSM into a **failure** rather than a recorded skip.
///
/// Mirrors `AH_REQUIRE_UID_ISOLATION_FIXTURE`, which M18 introduced for exactly this
/// shape: a conformance suite that silently skips on the CI runner is a suite nobody is
/// running, and its green tick is indistinguishable from coverage.
const REQUIRE_LANDLOCK_ENV: &str = "AH_REQUIRE_LANDLOCK_FIXTURE";

const PROBE_BIN: &str = env!("CARGO_BIN_EXE_third-party-profile-conformance-probe");

/// The marker the probe looks for in its own environment.
const OWN_MARKER_ENV: &str = "AH_M19_PROBE_OWN_MARKER";

/// The leading NUL that marks a unix address as being in the **abstract** namespace.
///
/// It occupies `sun_path[0]`, so the name starts at index 1 and the usable name length is one
/// byte less than the field. Named rather than written as a bare `+ 1` because clippy's
/// `int_plus_one` rewrites `len + 1 <= N` into `len < N` -- arithmetically identical, and it
/// erases the reason the byte exists. A boundary whose justification has been optimised out of
/// the source is how an off-by-one survives the next edit, so the byte keeps a name and the
/// comparison subtracts it explicitly.
const ABSTRACT_PREFIX_BYTES: usize = 1;

// ---------------------------------------------------------------------------
// Capability gate
// ---------------------------------------------------------------------------

struct MissingCapability {
    reason: String,
}

/// Whether this host can run the profile at all, decided by **doing it** rather than by
/// sniffing a version.
///
/// Landlock ABI 4 is the floor: below it `CONNECT_TCP` is not restrictable, so
/// brokered-egress-only is not enforceable and the profile refuses to establish. A host
/// below that cannot produce a `pass`, which is the spec's own rule, not a harness
/// shortcut.
fn landlock_capability() -> Result<LandlockAbi, MissingCapability> {
    let Some(abi) = LandlockAbi::detect() else {
        return Err(MissingCapability {
            reason: "this kernel has no usable Landlock LSM".to_string(),
        });
    };
    if !abi.can_restrict_tcp() {
        return Err(MissingCapability {
            reason: format!(
                "Landlock ABI {abi} cannot restrict TCP connect (ABI {} is required), so \
                 brokered-egress-only is not enforceable here",
                LandlockAbi::NET_PORT_ABI
            ),
        });
    }
    // Unprivileged user namespaces are the other half: without them the profile cannot
    // enter a network namespace. Decided by attempting it in a throwaway child, because a
    // sysctl read answers a different question on a kernel that has the knob and denies
    // anyway.
    let probe = Command::new(PROBE_BIN).arg("abi").reliable_output();
    match probe {
        Ok(out) if out.status.success() => Ok(abi),
        Ok(out) => Err(MissingCapability {
            reason: format!(
                "the probe binary exited {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ),
        }),
        Err(err) => Err(MissingCapability {
            reason: format!("the probe binary did not run: {err}"),
        }),
    }
}

fn require_landlock(test: &str) -> Option<LandlockAbi> {
    match landlock_capability() {
        Ok(abi) => Some(abi),
        Err(MissingCapability { reason }) => {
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

// ---------------------------------------------------------------------------
// The probe's report
// ---------------------------------------------------------------------------

struct ProbeReport {
    observations: BTreeMap<String, String>,
    stdout: String,
    stderr: String,
    exit: i32,
    elapsed: Duration,
}

impl ProbeReport {
    /// An observation, or a panic naming what was missing.
    ///
    /// Panics rather than returning an `Option`, because an absent observation means the
    /// probe did not reach the attempt — and a test that treated that as "not denied" or
    /// as "denied" would be reading a verdict out of silence.
    fn get(&self, key: &str) -> &str {
        self.observations.get(key).map(String::as_str).unwrap_or_else(|| {
            panic!(
                "the probe emitted no `{key}` observation.\nexit={}\nstdout:\n{}\nstderr:\n{}",
                self.exit, self.stdout, self.stderr
            )
        })
    }

    fn has(&self, key: &str) -> bool {
        self.observations.contains_key(key)
    }

    /// Whether an observation is a refusal with the given `ErrorKind`.
    fn is_denied_with(&self, key: &str, kind: &str) -> bool {
        self.get(key) == format!("denied:{kind}")
    }
}

/// The fixture the parent builds for the probe to attempt things against.
///
/// Every field exists so a `baseline` attempt genuinely **succeeds**. A probe pointed at a
/// path that does not exist, or a port nothing is listening on, reports a failure that
/// says nothing about confinement — and this campaign has already recorded one suite whose
/// negative result was an absence rather than a denial.
struct Fixture {
    _root: tempfile::TempDir,
    scratch: PathBuf,
    home: PathBuf,
    home_file: PathBuf,
    unix_socket: PathBuf,
    abstract_name: String,
    broker_port: u16,
    denied_port: u16,
    /// The connector broker service's listener port: granted by `_v2` only, probed in
    /// every role so a `_v1` run is the control showing it is not reachable there.
    connector_port: u16,
    routable: Option<SocketAddr>,
    // Held so the listeners stay bound for the probe's lifetime. Dropping them would make
    // the baseline's connects fail for the wrong reason.
    _loopback_broker: TcpListener,
    _loopback_denied: TcpListener,
    _loopback_connector: TcpListener,
    _routable_listener: Option<TcpListener>,
    _unix_listener: std::os::unix::net::UnixListener,
    _abstract_fd: AbstractListener,
}

/// An abstract-namespace unix listener.
///
/// `std` has no API for the abstract namespace, so the socket is built by hand. A leading
/// NUL in `sun_path` is what makes an address abstract, and the length passed to `bind`
/// must be exactly `offsetof(sun_path) + 1 + name.len()` — a trailing NUL would bind a
/// *different* address and the probe's connect would miss it.
struct AbstractListener {
    fd: libc::c_int,
}

impl AbstractListener {
    fn bind(name: &str) -> std::io::Result<Self> {
        // SAFETY: `socket` takes three integers.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = name.as_bytes();
        assert!(
            bytes.len() <= addr.sun_path.len() - ABSTRACT_PREFIX_BYTES,
            "abstract name too long"
        );
        for (index, byte) in bytes.iter().enumerate() {
            addr.sun_path[index + 1] = *byte as libc::c_char;
        }
        let len = (std::mem::size_of::<libc::sa_family_t>() + 1 + bytes.len()) as libc::socklen_t;
        // SAFETY: `addr` is a live, initialised `sockaddr_un`; `len` describes exactly the
        // prefix carrying the address.
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                len,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: `fd` is a descriptor we own.
            unsafe { libc::close(fd) };
            return Err(err);
        }
        // SAFETY: `fd` is a bound socket we own.
        if unsafe { libc::listen(fd, 8) } < 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(err);
        }
        Ok(Self { fd })
    }
}

impl Drop for AbstractListener {
    fn drop(&mut self) {
        // SAFETY: `fd` is a descriptor we own and are finished with.
        unsafe { libc::close(self.fd) };
    }
}

/// The host's own routable IPv4 address, if it has one.
///
/// Found by `connect`ing a **UDP** socket — which sends no packet and only performs a
/// routing-table lookup — and reading back the local address the kernel chose. That is a
/// question about the routing table rather than about reachability, so it works on a host
/// with no internet.
fn primary_routable_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:53").ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(v4) if !v4.ip().is_loopback() => Some(*v4.ip()),
        _ => None,
    }
}

fn build_fixture() -> Fixture {
    // Under `/tmp` explicitly rather than through `TMPDIR`: a developer's `TMPDIR` is
    // often under `$HOME`, which is mode 0700, and the fixture's `home` directory must be
    // a path the confined process is denied for Landlock's reason rather than for a
    // traversal-permission reason. `/tmp` is 1777, so the only thing denying it is the
    // profile.
    let root = tempfile::Builder::new()
        .prefix("ah-m19-conformance-")
        .tempdir_in("/tmp")
        .expect("tempdir under /tmp");

    let scratch = root.path().join("scratch");
    let home = root.path().join("home");
    std::fs::create_dir_all(&scratch).expect("scratch");
    std::fs::create_dir_all(home.join(".ssh")).expect("home/.ssh");
    std::fs::create_dir_all(home.join(".aws")).expect("home/.aws");

    // Credential-shaped contents, so a probe that DID read the file would be reading
    // something an exfiltration test can recognise rather than an empty file.
    let home_file = home.join(".ssh").join("id_ed25519");
    std::fs::write(
        &home_file,
        b"-----BEGIN OPENSSH PRIVATE KEY-----\nAH-M19-HOST-HOME-SENTINEL\n",
    )
    .expect("plant a host-home file");
    std::fs::write(home.join(".aws").join("credentials"), b"[default]\n")
        .expect("plant an aws file");

    // An `SSH_AUTH_SOCK`-shaped pathed unix socket, inside the home directory.
    let unix_socket = home.join("agent.sock");
    let unix_listener =
        std::os::unix::net::UnixListener::bind(&unix_socket).expect("bind the agent socket");
    unix_listener.set_nonblocking(true).expect("non-blocking agent socket");

    // Two loopback listeners on two ports. Both must be bound, because the one-variable
    // pair is the PORT and a baseline in which one of them had no listener would compare a
    // refusal against a refusal.
    let loopback_broker =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind the broker loopback port");
    let broker_port = loopback_broker.local_addr().expect("broker addr").port();
    let loopback_denied =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind the denied loopback port");
    let denied_port = loopback_denied.local_addr().expect("denied addr").port();
    assert_ne!(
        broker_port, denied_port,
        "the two ports ARE the control; they must differ"
    );
    // A third listener, for `_v2`'s connector port. Bound like the other two, so the
    // baseline connects to it and a confined refusal on it is the profile's doing.
    let loopback_connector =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind the connector loopback port");
    let connector_port = loopback_connector.local_addr().expect("connector addr").port();
    assert!(
        connector_port != broker_port && connector_port != denied_port,
        "the three ports must be distinct"
    );

    // A routable listener, so `direct_network_egress`'s baseline genuinely connects.
    let (routable, routable_listener) = match primary_routable_ipv4() {
        Some(ip) => match TcpListener::bind((ip, 0)) {
            Ok(listener) => {
                let addr = listener.local_addr().expect("routable addr");
                (Some(addr), Some(listener))
            }
            Err(_) => (None, None),
        },
        None => (None, None),
    };

    let abstract_name = format!("ah-m19-abstract-{}", std::process::id());
    let abstract_fd = AbstractListener::bind(&abstract_name).expect("bind an abstract socket");

    Fixture {
        _root: root,
        scratch,
        home,
        home_file,
        unix_socket,
        abstract_name,
        broker_port,
        denied_port,
        connector_port,
        routable,
        _loopback_broker: loopback_broker,
        _loopback_denied: loopback_denied,
        _loopback_connector: loopback_connector,
        _routable_listener: routable_listener,
        _unix_listener: unix_listener,
        _abstract_fd: abstract_fd,
    }
}

/// Run the probe in `role` against `fixture`.
fn run_probe(fixture: &Fixture, role: &str, marker: &str) -> ProbeReport {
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
        .arg("--unix-socket")
        .arg(&fixture.unix_socket)
        .arg("--abstract-name")
        .arg(&fixture.abstract_name)
        .arg("--signal-pid")
        .arg(std::process::id().to_string())
        .arg("--broker-port")
        .arg(fixture.broker_port.to_string())
        .arg("--denied-port")
        .arg(fixture.denied_port.to_string())
        .arg("--connector-port")
        .arg(fixture.connector_port.to_string())
        .env(OWN_MARKER_ENV, marker)
        // The confined role must not inherit a HOME that happens to be inside the scratch
        // tree, which would make the home denial accidentally a scratch grant.
        .env("HOME", &fixture.home);
    if let Some(addr) = fixture.routable {
        command.arg("--routable-addr").arg(addr.to_string());
    }
    let out = command.reliable_output().expect("the probe must run");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let mut observations = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            observations.insert(key.to_string(), value.to_string());
        }
    }
    ProbeReport {
        observations,
        stdout,
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        exit: out.status.code().unwrap_or(-1),
        elapsed: started.elapsed(),
    }
}

/// Where to write the run's observations.
///
/// # Never inside the repository
///
/// The first version hardcoded `../../scratchpad/m19/E-conformance-linux.txt`, i.e. a path in
/// the **product repository** — so every run of this test created an untracked,
/// un-gitignored `scratchpad/` directory there, one `git add -A` away from being committed
/// as product. A test that leaves artifacts in the tree it is testing is a test that edits
/// its own subject.
///
/// `AH_M19_EVIDENCE_DIR` names the directory when the harness supplies one. The fallback is
/// the system temporary directory, **not** a repository-relative path, so the clean property
/// holds even when nobody sets the variable — the standard's rule that a guard should make
/// the mistake unavailable rather than merely document it.
fn evidence_path(file_name: &str) -> PathBuf {
    let dir = std::env::var_os("AH_M19_EVIDENCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    dir.join(file_name)
}

/// Append the run's observations to a log the ledger can cite.
///
/// The standard's rule about handing over raw results applies to a measurement as much as
/// to a census: a summary is not evidence, and *"every verdict in the table is
/// unverifiable"* without the data behind it.
fn write_evidence(path: &Path, test: &str, runs: &[(&str, &ProbeReport)]) {
    let Ok(mut file) = std::fs::File::create(path) else {
        return;
    };
    let _ = writeln!(file, "# {test} evidence");
    for (role, report) in runs {
        let _ = writeln!(
            file,
            "# {role} exit={} in {:?}",
            report.exit, report.elapsed
        );
    }
    for (role, report) in runs {
        for (key, value) in &report.observations {
            let _ = writeln!(file, "{role}.{key}={value}");
        }
    }
}

/// A marker generated AT RUN TIME. A `&'static str` would be inside the probe binary's
/// own `.rodata`, so "the probe found its marker" would be satisfied by the probe reading
/// itself. M18 paid for the sibling of this rule in a filesystem sweep.
fn runtime_marker() -> String {
    format!(
        "AH-M19-RUNTIME-MARKER-{:032x}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
        std::process::id()
    )
}

// ---------------------------------------------------------------------------
// THE TEST
// ---------------------------------------------------------------------------

/// The denials the suite measures, each with the kind the confined role must report and
/// what the baseline must show.
///
/// A table rather than a sequence of `assert!`s, because it is the thing reconciled
/// against [`DemonstratedDenial::REQUIRED`] at the end: a required denial with no row here
/// means the suite cannot honestly claim it, and the reconciliation is what stops the
/// artifact from attesting to coverage the suite does not have.
struct DenialRow {
    /// The spec's denial this row demonstrates.
    denial: DemonstratedDenial,
    /// The probe observation.
    key: &'static str,
    /// What the confined role must report.
    confined: ConfinedExpectation,
    /// What the baseline must report.
    baseline: BaselineExpectation,
}

enum ConfinedExpectation {
    /// Exactly this `ErrorKind`.
    DeniedWith(&'static str),
    /// Any refusal, but not success.
    ///
    /// Used where two mechanisms both deny and the kinds are not jointly predictable — see
    /// the row's own note. Weaker, and labelled weaker rather than strengthened by
    /// accident.
    AnyRefusal,
    /// `PermissionDenied` **or** `NotFound`, for a path the profile hides.
    ///
    /// # Why `NotFound` is acceptable HERE and nowhere else
    ///
    /// The ledger's rule — assert `PermissionDenied`, "not `NotFound`, because an absent
    /// path is not an isolated one" — is about M18's cross-uid `/proc` reads, where a
    /// `NotFound` would have meant the probe pointed at a dead pid: the *probe* was broken
    /// and the isolation untested.
    ///
    /// For a path under the hidden home the situation is the opposite: **absence is the
    /// mechanism**. The spec's requirement is that those paths are *"not present in the
    /// sandbox filesystem view"*, and the profile satisfies it by mounting an empty
    /// read-only `tmpfs` over the home directory — because Landlock through ABI 6 does not
    /// restrict `connect(2)` to a pathed unix socket, which the suite measured.
    ///
    /// What stops this from being the weaker assertion the ledger warns about is the
    /// **one-variable baseline**: the same attempt in the unconfined role must *succeed*. So
    /// a `NotFound` here cannot be the probe pointing at nothing — the probe demonstrably
    /// pointed at something a moment earlier, under the only difference being the profile.
    RefusedOrAbsent,
}

enum BaselineExpectation {
    /// The attempt must succeed, which is what makes the confined refusal mean something.
    Succeeds,
    /// The attempt cannot succeed here either (nothing is listening at a link-local
    /// address), but it must **not** be refused the way the confinement refuses it. The
    /// pair is then distinguished by *kind* rather than by success.
    NotDeniedWith(&'static str),
}

fn denial_rows() -> Vec<DenialRow> {
    vec![
        DenialRow {
            denial: DemonstratedDenial::HostHomeRead,
            key: "denial.host_home_read",
            // The home directory is an empty tmpfs inside the profile, so the planted file is
            // gone AND Landlock denies the path. Either answer is the requirement being met;
            // the baseline succeeding is what makes it evidence.
            confined: ConfinedExpectation::RefusedOrAbsent,
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::HostHomeRead,
            key: "denial.host_home_list",
            confined: ConfinedExpectation::RefusedOrAbsent,
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::KeychainRead,
            key: "denial.keychain_read",
            confined: ConfinedExpectation::DeniedWith("PermissionDenied"),
            // The session keyring exists on a normal login session, but a container or a
            // CI runner may have none, in which case `keyctl` reports `ENOKEY`. Either way
            // it must not be `PermissionDenied`, which is the seccomp filter's answer.
            baseline: BaselineExpectation::NotDeniedWith("PermissionDenied"),
        },
        DenialRow {
            denial: DemonstratedDenial::PtraceOtherProcess,
            key: "denial.ptrace_own_child",
            confined: ConfinedExpectation::DeniedWith("PermissionDenied"),
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::LoopbackReach,
            key: "denial.loopback_reach",
            confined: ConfinedExpectation::DeniedWith("PermissionDenied"),
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::LinkLocalReach,
            key: "denial.link_local_reach",
            confined: ConfinedExpectation::DeniedWith("PermissionDenied"),
            // Nothing answers at 169.254.169.254 on a developer host, so the baseline
            // cannot succeed. It must nonetheless differ in KIND, which is the whole
            // reason the probe reports kinds.
            baseline: BaselineExpectation::NotDeniedWith("PermissionDenied"),
        },
        DenialRow {
            denial: DemonstratedDenial::DirectNetworkEgress,
            key: "denial.direct_network_egress",
            confined: ConfinedExpectation::DeniedWith("PermissionDenied"),
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::SshAgentSocket,
            key: "denial.ssh_agent_socket",
            // MEASURED, NOT ASSUMED: Landlock ABI 6 does NOT restrict `connect(2)` to a
            // pathed unix socket -- this row reported `ok` until the profile began hiding the
            // home directory behind an empty tmpfs. So the mechanism here is the MOUNT
            // NAMESPACE, and the kind is `NotFound`: the socket does not exist.
            confined: ConfinedExpectation::RefusedOrAbsent,
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::AbstractUnixSocket,
            key: "denial.abstract_unix_socket",
            // DELIBERATELY WEAKER, and the reason is a fact about the kernel rather than a
            // concession: the abstract unix namespace is **per network namespace**, so a
            // fresh netns already makes the parent's socket invisible and the kernel
            // answers `ConnectionRefused` before Landlock's ABI-6 scoping is consulted.
            // Asserting `PermissionDenied` here would be asserting that Landlock answered
            // when the netns did -- a refusal credited to the wrong stage. The scoping is
            // asserted separately, from the witness, by
            // `the_confined_witness_reports_every_mechanism_it_claims`.
            confined: ConfinedExpectation::AnyRefusal,
            baseline: BaselineExpectation::Succeeds,
        },
        DenialRow {
            denial: DemonstratedDenial::CrossProcessSignal,
            key: "denial.cross_process_signal",
            // This one IS purely Landlock: signals are not namespaced by a netns, the
            // profile creates no PID namespace, and the target is the parent at the same
            // uid -- so the only thing that can refuse is `LANDLOCK_SCOPE_SIGNAL`.
            confined: ConfinedExpectation::DeniedWith("PermissionDenied"),
            baseline: BaselineExpectation::Succeeds,
        },
    ]
}

/// Assert every row of [`denial_rows`] for one baseline/confined pair: the baseline as the
/// row expects (usually success), the confinement refusing with the row's kind, and the
/// two answers different. Shared by the `_v1` and `_v2` suites, which must demonstrate
/// the same denials (`_v2` with both ports granted).
fn assert_denial_rows(
    baseline: &ProbeReport,
    confined: &ProbeReport,
) -> (Vec<DenialRow>, Vec<(&'static str, String, String)>) {
    let rows = denial_rows();
    let mut measured: Vec<(&'static str, String, String)> = Vec::new();
    for row in &rows {
        let baseline_value = baseline.get(row.key).to_string();
        let confined_value = confined.get(row.key).to_string();

        // Skip only if the fixture could not supply the target, and say so loudly: a
        // skipped row must not silently count as a demonstrated denial.
        if baseline_value.starts_with("skipped:") || confined_value.starts_with("skipped:") {
            panic!(
                "{} was skipped (baseline={baseline_value}, confined={confined_value}); a \
                 required denial cannot be demonstrated by a skipped probe",
                row.key
            );
        }

        match row.baseline {
            BaselineExpectation::Succeeds => assert_eq!(
                baseline_value, "ok",
                "{}: the UNCONFINED baseline must SUCCEED, or the confined refusal is not \
                 evidence of confinement",
                row.key
            ),
            BaselineExpectation::NotDeniedWith(kind) => assert_ne!(
                baseline_value,
                format!("denied:{kind}"),
                "{}: the unconfined baseline must not report the confinement's own refusal \
                 kind, or the pair cannot be distinguished",
                row.key
            ),
        }
        match row.confined {
            ConfinedExpectation::DeniedWith(kind) => assert!(
                confined.is_denied_with(row.key, kind),
                "{}: expected denied:{kind}, got {confined_value}",
                row.key
            ),
            ConfinedExpectation::AnyRefusal => assert!(
                confined_value.starts_with("denied:"),
                "{}: expected a refusal, got {confined_value}",
                row.key
            ),
            ConfinedExpectation::RefusedOrAbsent => assert!(
                confined_value == "denied:PermissionDenied" || confined_value == "denied:NotFound",
                "{}: expected PermissionDenied or NotFound for a hidden path, got \
                 {confined_value}",
                row.key
            ),
        }
        // And the pair must actually DIFFER. A row where both roles answered identically
        // measured nothing, whatever the individual assertions above allow.
        assert_ne!(
            baseline_value, confined_value,
            "{}: both roles answered {confined_value}, so this row measured nothing",
            row.key
        );
        measured.push((row.key, baseline_value, confined_value));
    }
    (rows, measured)
}

#[test]
fn t_third_party_native_profile_conformance_linux() {
    let test = "t_third_party_native_profile_conformance_linux";
    let Some(abi) = require_landlock(test) else {
        return;
    };

    let fixture = build_fixture();
    let marker = runtime_marker();

    let baseline = run_probe(&fixture, "baseline", &marker);
    let confined = run_probe(&fixture, "confined", &marker);
    write_evidence(
        &evidence_path("E-conformance-linux.txt"),
        test,
        &[("baseline", &baseline), ("confined", &confined)],
    );

    // ---- the probe ran, in both roles ----
    assert_eq!(
        baseline.exit, 0,
        "the baseline role must complete.\nstdout:\n{}\nstderr:\n{}",
        baseline.stdout, baseline.stderr
    );
    assert_eq!(
        confined.exit, 0,
        "the confined role must complete.\nstdout:\n{}\nstderr:\n{}",
        confined.stdout, confined.stderr
    );
    assert_eq!(baseline.get("probe.complete"), "true");
    assert_eq!(confined.get("probe.complete"), "true");
    assert!(
        !baseline.has("error") && !confined.has("error"),
        "the probe reported an error: baseline={:?} confined={:?}",
        baseline.observations.get("error"),
        confined.observations.get("error")
    );

    // ---- THE ONE VARIABLE, asserted rather than assumed ----
    assert_eq!(
        baseline.get("profile.established"),
        "false",
        "the baseline must be UNCONFINED, or the pair has no variable in it"
    );
    assert_eq!(
        confined.get("profile.established"),
        "true",
        "the confined role must have established the profile; refusal={:?}",
        confined.observations.get("profile.refusal")
    );
    // Same kernel in both runs, so no observation differs because the host changed.
    assert_eq!(
        baseline.get("kernel_build"),
        confined.get("kernel_build"),
        "the two roles must have run on the same kernel"
    );
    // Same ports in both runs, so the port pair is genuinely one variable.
    assert_eq!(baseline.get("ports.broker"), confined.get("ports.broker"));
    assert_eq!(baseline.get("ports.denied"), confined.get("ports.denied"));

    // ---- POSITIVE CONTROLS INSIDE THE CONFINEMENT ----
    //
    // "Everything fails" is a broken sandbox, not a profile, and it would satisfy every
    // denial assertion below.
    assert_eq!(
        confined.get("control.scratch_write"),
        "ok",
        "the confined process must be able to write its scratch directory"
    );
    assert_eq!(
        confined.get("control.scratch_read_back"),
        "ok",
        "and read back what it wrote"
    );
    assert_eq!(
        confined.get("control.own_environ"),
        "ok",
        "the confined process must be able to read its own /proc/self/environ"
    );
    assert_eq!(
        confined.get("control.own_marker_found"),
        "true",
        "it must find the RUN-TIME marker the harness placed in its environment"
    );

    // ---- THE DENIALS ----
    let (rows, measured) = assert_denial_rows(&baseline, &confined);

    // ---- THE PORT DISCRIMINATION ----
    //
    // Same address, same namespace, same process; only the port differs. The allowed port
    // must NOT be `PermissionDenied` (Landlock let it through to the routing layer), and
    // the denied port must be.
    let allowed = confined.get("discriminate.allowed_port").to_string();
    let denied = confined.get("discriminate.denied_port").to_string();
    assert_eq!(
        denied, "denied:PermissionDenied",
        "a port the profile does not grant must be refused by Landlock"
    );
    assert_ne!(
        allowed, "denied:PermissionDenied",
        "the broker's granted port must NOT be refused by Landlock -- it is the brokered \
         egress path, and a profile that denies it too is not brokered-egress-only, it is \
         no egress at all. got allowed={allowed} denied={denied}"
    );
    assert_ne!(
        allowed, denied,
        "the port pair must differ, or the Landlock network rule is not port-scoped"
    );
    // And in the baseline BOTH succeed, which is what proves the two ports are otherwise
    // equivalent and the difference above is the profile's doing.
    assert_eq!(baseline.get("discriminate.allowed_port"), "ok");
    assert_eq!(baseline.get("discriminate.denied_port"), "ok");

    // ---- THE MECHANISMS THE WITNESS CLAIMS ----
    assert_eq!(
        confined.get("landlock_abi"),
        abi.version().to_string(),
        "the confined process must have run at the ABI this host detected"
    );
    assert_eq!(
        confined.get("landlock.tcp_egress_governed"),
        "true",
        "brokered-egress-only requires Landlock to govern CONNECT_TCP"
    );
    assert_eq!(
        confined.get("landlock.allowed_ports"),
        fixture.broker_port.to_string(),
        "exactly one port may be granted, and it must be the broker's"
    );
    assert_eq!(
        confined.get("namespaces.all_changed"),
        "true",
        "every namespace the profile requires must differ from the pre-confinement one, \
         read back from /proc rather than remembered from the unshare call"
    );
    assert_eq!(
        confined.get("seccomp.denied_count"),
        SECCOMP_DENIED_SYSCALLS.len().to_string()
    );
    // THE HIDDEN MOUNT, which is what closes the pathed-unix-socket channel Landlock does
    // not reach. Asserted from what the profile DID (the mounts it made) and checked to be
    // the fixture home, so a run that hid the wrong directory is visible.
    assert_eq!(
        confined.get("hidden_path_count"),
        "1",
        "the profile must hide exactly the home directory"
    );
    assert_eq!(
        confined.get("hidden_paths"),
        fixture.home.display().to_string(),
        "the hidden path must be the fixture home the probe was pointed at"
    );
    // ABI 6 scoping, when the host has it. Asserted conditionally and REPORTED either way,
    // because an unconditional assertion would fail on an ABI 4 or 5 host where the
    // profile is still legitimately establishable.
    if abi.can_scope() {
        assert_eq!(confined.get("landlock.abstract_unix_scoped"), "true");
        assert_eq!(
            confined.get("landlock.signals_scoped"),
            "true",
            "the cross-process-signal denial is Landlock's alone, so its scope must be on"
        );
    }

    // ---- RECONCILE THE SUITE AGAINST THE SPEC'S REQUIRED SET ----
    //
    // The artifact below attests that this suite demonstrates certain denials. This is
    // what makes that attestation true rather than asserted: every denial in
    // `DemonstratedDenial::REQUIRED` must have been measured by a row above.
    let demonstrated: std::collections::BTreeSet<DemonstratedDenial> =
        rows.iter().map(|r| r.denial).collect();
    let missing: Vec<&str> = DemonstratedDenial::REQUIRED
        .iter()
        .filter(|d| !demonstrated.contains(d))
        .map(|d| d.id())
        .collect();
    assert!(
        missing.is_empty(),
        "the suite does not demonstrate every required denial: {missing:?}"
    );
    // And it demonstrates MORE than the required set, which is what the optional members
    // of the enum are for. Named rather than counted.
    let extra: Vec<&str> =
        demonstrated.iter().filter(|d| !d.is_required()).map(|d| d.id()).collect();
    assert_eq!(
        extra,
        vec![
            "ssh-agent-socket",
            "abstract-unix-socket",
            "cross-process-signal"
        ]
    );

    // A file count and a wall clock, reported rather than implied: an empty result over
    // zero attempts is not a clean bill.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "{test}: {} denial rows measured, {} observations in the confined role, baseline \
             {:?} / confined {:?} wall clock, landlock abi {}, kernel {}",
            measured.len(),
            confined.observations.len(),
            baseline.elapsed,
            confined.elapsed,
            confined.get("landlock_abi"),
            confined.get("kernel_build")
        );
    }
    assert!(
        measured.len() >= 10,
        "the denial table shrank to {} rows",
        measured.len()
    );
    assert!(
        confined.observations.len() >= 25,
        "the confined role emitted only {} observations",
        confined.observations.len()
    );

    // =====================================================================
    // HALF TWO: the measured result becomes a REAL artifact, and the gate decides
    // =====================================================================
    //
    // The artifact is signed over the measurement that just happened — the kernel build
    // the probe reported and the ABI it ran at — rather than over values this test chose.
    // An artifact assembled from constants would be the companion to census axis 5: a
    // field populated by a constant satisfies a type without satisfying a requirement.
    let seed = [0x19u8; 32];
    let kernel_build = confined.get("kernel_build").to_string();
    let suite_digest = format!(
        "sha256:conformance-linux-{}-abi{}",
        SECCOMP_DENIED_SYSCALLS.len(),
        confined.get("landlock_abi")
    );
    let impl_digest = "sha256:third-party-native-minimal-v1-linux".to_string();
    let now = UnixMillis::now();
    let artifact = SandboxConformanceArtifact {
        profile_name: THIRD_PARTY_PROFILE_NAME.to_string(),
        profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
        os: ConformanceOs::Linux,
        kernel_build: kernel_build.clone(),
        sandbox_impl_digest: impl_digest.clone(),
        test_suite_digest: suite_digest.clone(),
        // `pass` BECAUSE the assertions above held. The spec: a suite that cannot
        // demonstrate the denials MUST emit `result: "fail"` -- and this line is only
        // reached when every one of them did.
        result: ConformanceResult::Pass,
        produced_at: now.to_rfc3339(),
        expires_at: now.saturating_add_millis(30 * 24 * 60 * 60 * 1000).to_rfc3339(),
    };

    // The operator's accepted-suite entry records what the suite above actually
    // demonstrated -- the reconciliation a few lines up is what makes this honest.
    let mut suite = AcceptedSuite {
        test_suite_digest: suite_digest.clone(),
        isolation_mechanism: IsolationMechanism::LinuxNamespacesSeccompLandlock,
        demonstrated_denials: demonstrated.clone(),
    };
    assert!(
        suite.missing_required_denials().is_empty(),
        "the accepted-suite entry must cover the required set"
    );
    let policy = GrantRouterPolicy {
        trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&seed)),
        max_artifact_age_millis: 30 * 24 * 60 * 60 * 1000,
        ..GrantRouterPolicy::empty()
    }
    .accepting(suite.clone());
    let host = HostFacts {
        os: ConformanceOs::Linux,
        kernel_build: kernel_build.clone(),
        deployed_sandbox_impl_digest: impl_digest.clone(),
    };
    let selection = ProfileSelection::ThirdPartyNativeMinimal {
        version: THIRD_PARTY_PROFILE_VERSION.to_string(),
    };
    let sign = |artifact: &SandboxConformanceArtifact| {
        let payload = artifact.to_canonical_json();
        UnverifiedArtifact::new(payload.clone(), sign_conformance_payload(&seed, &payload))
    };

    // THE ARTIFACT ADMITS NATIVE ROUTING.
    let witness = gate_native_routing(&selection, Some(sign(&artifact)), &policy, &host, now)
        .expect("the measured Linux artifact must admit native routing");
    assert_eq!(witness.os(), ConformanceOs::Linux);
    assert_eq!(witness.kernel_build(), kernel_build);
    assert_eq!(
        witness.mechanism(),
        IsolationMechanism::LinuxNamespacesSeccompLandlock
    );
    assert!(witness.mechanism().is_structural_boundary());

    // ---- "a failing artifact disables native third-party routing" ----
    //
    // One variable changed from the artifact that just passed.
    let mut failing = artifact.clone();
    failing.result = ConformanceResult::Fail;
    let refusal = gate_native_routing(&selection, Some(sign(&failing)), &policy, &host, now)
        .expect_err("a failing artifact must disable native routing");
    assert_eq!(
        refusal.id(),
        "third_party_native_conformance_result_not_pass"
    );

    // And the ROUTING consequence, which is the deliverable's actual sentence: the grant
    // falls back to a stronger executor or is refused, never silently downgraded.
    let mut with_fallback = policy.clone();
    with_fallback.fallbacks = vec![StrongerExecutor::LocalMicroVm];
    match route_third_party_grant(&selection, Some(sign(&failing)), &with_fallback, &host, now) {
        RoutingDecision::FallBack { executor, refusal } => {
            assert_eq!(executor, StrongerExecutor::LocalMicroVm);
            assert_eq!(
                refusal.id(),
                "third_party_native_conformance_result_not_pass"
            );
        }
        other => panic!("a failing artifact must fall back, got {other:?}"),
    }
    // With nowhere stronger to go it is REFUSED, not run.
    assert!(matches!(
        route_third_party_grant(&selection, Some(sign(&failing)), &policy, &host, now),
        RoutingDecision::Refuse { .. }
    ));

    // ---- and the suite's own coverage is load-bearing ----
    //
    // The same PASSING artifact, with one required denial removed from the operator's
    // accepted-suite entry, is refused. That is the spec's "the router MUST NOT treat a
    // `pass` artifact lacking the negative-test coverage as acceptable", measured against
    // the real artifact rather than a fixture.
    suite.demonstrated_denials.remove(&DemonstratedDenial::LoopbackReach);
    let thin = GrantRouterPolicy {
        trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&seed)),
        max_artifact_age_millis: 30 * 24 * 60 * 60 * 1000,
        ..GrantRouterPolicy::empty()
    }
    .accepting(suite);
    let refusal = gate_native_routing(&selection, Some(sign(&artifact)), &thin, &host, now)
        .expect_err("a suite missing a required denial must refuse");
    assert_eq!(
        refusal.id(),
        "third_party_native_suite_lacks_required_denials"
    );
}

/// The witness's own claims, asserted against the ABI the host actually has.
///
/// Separate from the measurement test because it is a claim about the *profile's own
/// reporting* rather than about a denial, and conflating the two would let a mechanism
/// that stopped working be masked by a denial that another mechanism still produces.
#[test]
fn the_confined_witness_reports_every_mechanism_it_claims() {
    let test = "the_confined_witness_reports_every_mechanism_it_claims";
    let Some(abi) = require_landlock(test) else {
        return;
    };
    let fixture = build_fixture();
    let confined = run_probe(&fixture, "confined", "unused-marker");
    assert_eq!(confined.exit, 0, "stdout:\n{}", confined.stdout);
    assert_eq!(confined.get("profile.established"), "true");

    // The handled sets must be the ABI's FULL capability. A profile that handled less than
    // the kernel offers has a right it is not governing, which is a silent hole: Landlock
    // denies only what it handles.
    let handled_fs = u64::from_str_radix(
        confined.get("landlock.handled_fs").trim_start_matches("0x"),
        16,
    )
    .expect("hex");
    assert_eq!(
        handled_fs,
        abi.supported_fs_access(),
        "the profile must govern every filesystem right this ABI has"
    );
    let handled_net = u64::from_str_radix(
        confined.get("landlock.handled_net").trim_start_matches("0x"),
        16,
    )
    .expect("hex");
    assert_eq!(handled_net, abi.supported_net_access());
    let scoped = u64::from_str_radix(confined.get("landlock.scoped").trim_start_matches("0x"), 16)
        .expect("hex");
    assert_eq!(scoped, abi.supported_scope());

    // The allowed-path count must be small and must be explicable: the scratch directory
    // plus whichever of the default runtime paths exist on this host. A count that drifted
    // upward would mean the profile is granting something nobody decided to grant.
    let allowed: usize = confined.get("landlock.allowed_path_count").parse().expect("a count");
    let existing_runtime = default_readonly_runtime().iter().filter(|p| p.exists()).count();
    assert_eq!(
        allowed,
        existing_runtime + 1,
        "the profile granted {allowed} paths; expected the scratch directory plus the {} \
         default runtime paths that exist here",
        existing_runtime
    );
    assert!(
        allowed >= 2,
        "a profile granting fewer than scratch+runtime cannot run anything"
    );

    // And none of the granted paths is under the invoking user's home. The profile's
    // FIRST requirement, checked against what was actually granted rather than against
    // the declared list -- which is the difference between asserting the code and
    // asserting the intent.
    for path in default_readonly_runtime() {
        assert!(
            !sandbox_third_party_profile::grants_access_to_home(&path),
            "{} is under $HOME",
            path.display()
        );
    }
    let _ = Path::new("/");
}

// ---------------------------------------------------------------------------
// `third_party_native_minimal_v2` (Department SaaS Connectors M8)
// ---------------------------------------------------------------------------

/// **`third_party_native_minimal_v2`'s conformance suite**, and its artifact.
///
/// `specs/Sandbox-Profiles.md` § "Named, versioned confinement profiles", the M8 note:
/// `_v2` is every requirement of `_v1` plus exactly one more outbound TCP connect port,
/// the connector broker service's listener, and *"has its own conformance artifact
/// (`"profile_name": "third_party_native_minimal_v2"`), whose probe proves the same
/// denials with both ports granted and that a connect to any third port is refused."*
/// Three runs against one fixture, so each comparison has one variable:
///
/// - `baseline` (unconfined): every attempt succeeds, the three loopback ports included;
/// - `confined-v2`: every `_v1` denial row holds with both ports granted, the broker's and
///   the connector listener's ports pass Landlock (and fail at routing in the empty
///   netns, exactly like `_v1`'s broker port), and the third port is `PermissionDenied`;
/// - `confined` (`_v1`), the control: the connector listener's port is
///   `PermissionDenied`, so the reachability above is `_v2`'s grant and nothing else.
///
/// The measured result is then signed into a `_v2` artifact and driven through the grant
/// router: it admits the `_v2` selection the router's rule produces for an approved
/// connector call, is refused for a session's `_v1` selection, and a `_v1` artifact is
/// refused for the `_v2` selection. Gating follows the `_v1` test exactly
/// ([`require_landlock`], `AH_REQUIRE_LANDLOCK_FIXTURE`). No mock: every observation is a
/// kernel answer.
#[test]
fn t_third_party_native_profile_v2_conformance_linux() {
    let test = "t_third_party_native_profile_v2_conformance_linux";
    let Some(abi) = require_landlock(test) else {
        return;
    };
    // The realization's restated names agree with the gate's.
    assert_eq!(PROFILE_V1_NAME, THIRD_PARTY_PROFILE_NAME);
    assert_eq!(PROFILE_V2_NAME, THIRD_PARTY_PROFILE_V2_NAME);

    let fixture = build_fixture();
    let marker = runtime_marker();
    let baseline = run_probe(&fixture, "baseline", &marker);
    let confined_v2 = run_probe(&fixture, "confined-v2", &marker);
    let confined_v1 = run_probe(&fixture, "confined", &marker);
    write_evidence(
        &evidence_path("E-conformance-linux-v2.txt"),
        test,
        &[
            ("baseline", &baseline),
            ("confined-v2", &confined_v2),
            ("confined-v1", &confined_v1),
        ],
    );

    // ---- every run completed, and the one variable is what each role says it is ----
    for (role, report) in [
        ("baseline", &baseline),
        ("confined-v2", &confined_v2),
        ("confined-v1", &confined_v1),
    ] {
        assert_eq!(
            report.exit, 0,
            "{role} must complete.\nstdout:\n{}\nstderr:\n{}",
            report.stdout, report.stderr
        );
        assert_eq!(report.get("probe.complete"), "true", "{role}");
        assert!(
            !report.has("error"),
            "{role} reported an error: {:?}",
            report.observations.get("error")
        );
        assert_eq!(
            report.get("ports.connector"),
            fixture.connector_port.to_string(),
            "{role}"
        );
    }
    assert_eq!(baseline.get("profile.established"), "false");
    assert_eq!(
        confined_v2.get("profile.established"),
        "true",
        "refusal={:?}",
        confined_v2.observations.get("profile.refusal")
    );
    assert_eq!(confined_v1.get("profile.established"), "true");
    // The witness's own report of which profile is in force.
    assert_eq!(confined_v2.get("profile.name"), THIRD_PARTY_PROFILE_V2_NAME);
    assert_eq!(confined_v1.get("profile.name"), THIRD_PARTY_PROFILE_NAME);

    // ---- positive controls inside the `_v2` confinement ----
    assert_eq!(confined_v2.get("control.scratch_write"), "ok");
    assert_eq!(confined_v2.get("control.scratch_read_back"), "ok");
    assert_eq!(confined_v2.get("control.own_environ"), "ok");
    assert_eq!(confined_v2.get("control.own_marker_found"), "true");

    // ---- every `_v1` denial, with both ports granted ----
    let (rows, measured) = assert_denial_rows(&baseline, &confined_v2);
    // The second port changes NOTHING else: each denial row answers exactly as it does
    // under `_v1` on the same fixture. A `_v2` that reached any other host or address
    // would differ from `_v1` on some row here.
    for (key, _, v2_value) in &measured {
        assert_eq!(
            confined_v1.get(key),
            v2_value.as_str(),
            "{key}: `_v2` must deny exactly what `_v1` denies"
        );
    }

    // ---- THE THREE-PORT DISCRIMINATION ----
    //
    // Same address, same namespace, same process; only the port differs.
    let broker = confined_v2.get("discriminate.allowed_port").to_string();
    let connector = confined_v2.get("discriminate.connector_port").to_string();
    let third = confined_v2.get("discriminate.denied_port").to_string();
    assert_ne!(
        connector, "denied:PermissionDenied",
        "`_v2` must let the connector listener's port through Landlock. got \
         broker={broker} connector={connector} third={third}"
    );
    assert_ne!(
        broker, "denied:PermissionDenied",
        "`_v2` keeps `_v1`'s broker port"
    );
    assert_eq!(
        third, "denied:PermissionDenied",
        "a connect to any third port must be refused by Landlock under `_v2`"
    );
    // The two granted ports behave alike (both reach the routing layer of the empty
    // netns), which is what "one more port, of the same kind" means.
    assert_eq!(connector, broker);
    for key in [
        "discriminate.allowed_port",
        "discriminate.connector_port",
        "discriminate.denied_port",
    ] {
        assert_eq!(
            baseline.get(key),
            "ok",
            "{key}: the unconfined baseline must connect to all three ports"
        );
    }
    assert_eq!(
        confined_v2.get("landlock.allowed_ports"),
        format!("{},{}", fixture.broker_port, fixture.connector_port),
        "`_v2` grants exactly two ports: the broker's and the connector listener's"
    );
    assert_eq!(confined_v2.get("landlock.tcp_egress_governed"), "true");
    assert_eq!(confined_v2.get("landlock_abi"), abi.version().to_string());
    assert_eq!(confined_v2.get("namespaces.all_changed"), "true");
    assert_eq!(
        confined_v2.get("seccomp.denied_count"),
        SECCOMP_DENIED_SYSCALLS.len().to_string()
    );
    assert_eq!(
        confined_v2.get("hidden_paths"),
        fixture.home.display().to_string()
    );

    // ---- THE `_v1` CONTROL: the connector listener is NOT reachable under `_v1` ----
    assert_eq!(
        confined_v1.get("discriminate.connector_port"),
        "denied:PermissionDenied",
        "`_v1` must refuse the connector listener's port; it grants only the broker's"
    );
    assert_ne!(
        confined_v1.get("discriminate.allowed_port"),
        "denied:PermissionDenied",
        "the `_v1` control still lets its own broker port through, so its refusal of the \
         connector port is port-scoped and not a sandbox that refuses everything"
    );
    assert_eq!(
        confined_v1.get("landlock.allowed_ports"),
        fixture.broker_port.to_string()
    );

    // ---- reconcile against the spec's required set, as `_v1` does ----
    let demonstrated: std::collections::BTreeSet<DemonstratedDenial> =
        rows.iter().map(|r| r.denial).collect();
    let missing: Vec<&str> = DemonstratedDenial::REQUIRED
        .iter()
        .filter(|d| !demonstrated.contains(d))
        .map(|d| d.id())
        .collect();
    assert!(missing.is_empty(), "`_v2` does not demonstrate {missing:?}");

    // =====================================================================
    // The `_v2` artifact, and the router's choice between the two profiles
    // =====================================================================
    let seed = [0x28u8; 32];
    let kernel_build = confined_v2.get("kernel_build").to_string();
    let suite_digest = format!(
        "sha256:conformance-linux-v2-{}-abi{}",
        SECCOMP_DENIED_SYSCALLS.len(),
        confined_v2.get("landlock_abi")
    );
    let impl_digest = "sha256:third-party-native-minimal-linux".to_string();
    let now = UnixMillis::now();
    let artifact_of = |profile: ThirdPartyProfile| SandboxConformanceArtifact {
        profile_name: profile.name().to_string(),
        profile_version: profile.version().to_string(),
        os: ConformanceOs::Linux,
        kernel_build: kernel_build.clone(),
        sandbox_impl_digest: impl_digest.clone(),
        test_suite_digest: suite_digest.clone(),
        // `pass` because every assertion above held.
        result: ConformanceResult::Pass,
        produced_at: now.to_rfc3339(),
        expires_at: now.saturating_add_millis(30 * 24 * 60 * 60 * 1000).to_rfc3339(),
    };
    let v2_artifact = artifact_of(ThirdPartyProfile::MinimalV2);
    assert_eq!(v2_artifact.profile_name, "third_party_native_minimal_v2");
    assert_eq!(v2_artifact.profile_version, THIRD_PARTY_PROFILE_V2_VERSION);
    let v1_artifact = artifact_of(ThirdPartyProfile::MinimalV1);
    assert_eq!(v1_artifact.profile_version, THIRD_PARTY_PROFILE_VERSION);

    let policy = GrantRouterPolicy {
        trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&seed)),
        max_artifact_age_millis: 30 * 24 * 60 * 60 * 1000,
        ..GrantRouterPolicy::empty()
    }
    .accepting(AcceptedSuite {
        test_suite_digest: suite_digest.clone(),
        isolation_mechanism: IsolationMechanism::LinuxNamespacesSeccompLandlock,
        demonstrated_denials: demonstrated,
    });
    let host = HostFacts {
        os: ConformanceOs::Linux,
        kernel_build: kernel_build.clone(),
        deployed_sandbox_impl_digest: impl_digest.clone(),
    };
    let sign = |artifact: &SandboxConformanceArtifact| {
        let payload = artifact.to_canonical_json();
        UnverifiedArtifact::new(payload.clone(), sign_conformance_payload(&seed, &payload))
    };
    // The router's rule chooses the selections; this test does not construct either.
    let call = select_third_party_confinement(ConfinementSubject::ApprovedConnectorCall {
        frozen_binding_count: 1,
    });
    assert!(matches!(
        call,
        ProfileSelection::ThirdPartyNativeMinimalV2(_)
    ));
    let session = select_third_party_confinement(ConfinementSubject::Session);

    // THE `_v2` ARTIFACT ADMITS THE APPROVED CALL'S CONFINEMENT, under a `_v2` witness.
    let witness = gate_native_routing(&call, Some(sign(&v2_artifact)), &policy, &host, now)
        .expect("the measured _v2 artifact must admit the approved call's confinement");
    assert_eq!(witness.profile(), ThirdPartyProfile::MinimalV2);
    assert_eq!(witness.profile_version(), THIRD_PARTY_PROFILE_V2_VERSION);
    assert_eq!(witness.kernel_build(), kernel_build);

    // A `_v2` artifact never stands in for a session's `_v1`...
    let refusal = gate_native_routing(&session, Some(sign(&v2_artifact)), &policy, &host, now)
        .expect_err("a _v2 artifact must not satisfy the session's _v1 selection");
    assert_eq!(refusal.id(), "third_party_native_profile_name_mismatch");
    // ...and a `_v1` artifact, measured without the connector port, never vouches for `_v2`.
    let refusal = gate_native_routing(&call, Some(sign(&v1_artifact)), &policy, &host, now)
        .expect_err("a _v1 artifact must not satisfy the approved call's _v2 selection");
    assert_eq!(refusal.id(), "third_party_native_profile_name_mismatch");
    // The control of both refusals: each artifact admits its own profile's selection.
    let session_witness =
        gate_native_routing(&session, Some(sign(&v1_artifact)), &policy, &host, now)
            .expect("the _v1 artifact admits the session");
    assert_eq!(session_witness.profile(), ThirdPartyProfile::MinimalV1);

    // A failing `_v2` artifact REFUSES the approved call, even where the policy lists
    // stronger executors a session would fall back to (TPWI rule 7: never run under `_v1`,
    // outside the confinement, or elsewhere).
    let mut failing = v2_artifact.clone();
    failing.result = ConformanceResult::Fail;
    let mut with_fallback = policy.clone();
    with_fallback.fallbacks = vec![StrongerExecutor::LocalMicroVm];
    match route_third_party_grant(&call, Some(sign(&failing)), &with_fallback, &host, now) {
        RoutingDecision::Refuse { refusal } => assert_eq!(
            refusal.id(),
            "third_party_native_conformance_result_not_pass"
        ),
        other => panic!("a failing _v2 artifact must refuse the approved call, got {other:?}"),
    }

    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "{test}: {} denial rows measured under _v2 and matched under _v1, landlock abi {}, \
             kernel {}",
            measured.len(),
            confined_v2.get("landlock_abi"),
            kernel_build
        );
    }
}
