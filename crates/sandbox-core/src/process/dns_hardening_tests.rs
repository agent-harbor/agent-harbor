// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for two defects. The in-netns filtering DNS resolver
//! (EX8b) kept every capability of the sandbox's namespace root. The network
//! setup executed `ip`, `nft` and `slirp4netns` by bare name. Together they
//! let a program the agent planted in a writable `PATH` directory run with
//! `CAP_NET_ADMIN` on the agent's next lookup, and delete the egress and
//! loopback tables.
//!
//! # How they run
//!
//! Each test runs as two processes.
//!
//! The outer one stands for the launcher, in the initial user namespace:
//! - it plants fake `ip`, `nft` and `slirp4netns` in a directory the "agent"
//!   owns. Each fake appends a line to a marker file when it runs;
//! - it resolves the real helpers the way a launch does, with that directory
//!   first on `PATH`;
//! - it runs the same test again under `unshare --user --net`, with the
//!   planted directory still first on `PATH`.
//!
//! The inner one runs in a new user and network namespace, holding the
//! namespace's capabilities: the state the sandbox's setup and its resolver
//! run in. It is the namespace's root (`--map-root-user`), or, like the
//! production uid map, a non-root uid that keeps them (`--map-user
//! --keep-caps`). It drives the code under test: the setup's
//! `ip`/`nft`/`slirp4netns` calls and `spawn_filtering_resolver`, against a
//! stub upstream DNS server on loopback.
//!
//! The tests need `unshare` (util-linux; 2.38 or later for the non-root
//! mapping), user namespaces, and an `nft` reached through root-controlled
//! entries. The setup test's `ip` and `slirp4netns` parts also need those
//! helpers. A missing requirement is recorded as a skip (`ci_skip_tracker`)
//! and in the test's log.

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};

use super::dns_filter::{self, NFT_SET_V4, NFT_TABLE, RESOLVER_FW_MARK, ResolverConfig};
use super::network_helpers::{HelperSearch, NetworkHelper, NetworkHelpers, TrustedHelper};
use super::{ProcessConfig, ProcessManager};
use crate::tests::TestLog;

/// Set, to the test's name, in the re-executed inner process.
const INNER_ENV: &str = "AH_SANDBOX_CORE_DNS_HARDENING_INNER";
/// The file a planted helper appends to when it runs. The inner process
/// writes the parts it could not run to [`NOT_RUN_FILE`] beside it.
const MARKER_ENV: &str = "AH_SANDBOX_CORE_DNS_HARDENING_MARKER";
/// See [`MARKER_ENV`].
const NOT_RUN_FILE: &str = "not-run";
/// The helpers the outer process resolved, one variable per helper (empty
/// when it found none).
const HELPER_ENV: [(NetworkHelper, &str); 3] = [
    (NetworkHelper::Ip, "AH_SANDBOX_CORE_DNS_HARDENING_IP"),
    (NetworkHelper::Nft, "AH_SANDBOX_CORE_DNS_HARDENING_NFT"),
    (
        NetworkHelper::Slirp4netns,
        "AH_SANDBOX_CORE_DNS_HARDENING_SLIRP4NETNS",
    ),
];
/// The address the stub upstream answers every query with (TEST-NET-1).
const ANSWER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);
/// The one name the resolver allows.
const ALLOWED: &str = "allowed.test";
/// The owner of the planted directory when the tests run as root: an
/// unprivileged account, standing for the sandboxed agent.
const AGENT_UID: u32 = 4242;
/// The inner process's uid under [`Mapping::NonRoot`], standing for the
/// user's own uid that the production uid map gives the sandbox.
const SANDBOX_UID: u32 = 1000;
/// `CAP_NET_ADMIN` (12 in `<linux/capability.h>`) as a capability mask, as
/// `/proc/<pid>/status` prints it. Spelled out here rather than taken from the
/// code under test.
const NET_ADMIN_MASK: u64 = 1 << 12;

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// With a planted `nft` first on `PATH`, an allowed lookup admits the answer
/// through the `nft` the launcher resolved, and never runs the planted one.
#[test]
fn dns_resolver_never_runs_a_planted_nft() {
    const NAME: &str = "dns_resolver_never_runs_a_planted_nft";
    if is_inner(NAME) {
        let outcome = run_resolver_scenario();
        assert_eq!(
            outcome.planted_ran, None,
            "the resolver ran a planted helper from PATH"
        );
        assert!(
            outcome.admitted,
            "the allowed answer {ANSWER} is not in the nft set: {}",
            outcome.listed
        );
        return;
    }
    run_outer(NAME, Planting::FirstOnPath, Mapping::Root);
}

/// With planted `ip`, `nft` and `slirp4netns` first on `PATH`, the launcher
/// resolves the real ones, and the setup's loopback and ruleset steps and
/// the launcher's `slirp4netns` spawn run those, never the planted ones.
#[test]
fn dns_setup_never_runs_planted_network_helpers() {
    const NAME: &str = "dns_setup_never_runs_planted_network_helpers";
    if is_inner(NAME) {
        run_setup_scenario();
        return;
    }
    run_outer(NAME, Planting::FirstOnPath, Mapping::Root);
}

/// Once ready, the resolver holds `CAP_NET_ADMIN` alone, with an empty
/// inheritable and ambient set, a bounding set of that one capability, and
/// `NO_NEW_PRIVS` set. It starts as the full-capability root of the
/// namespace.
#[test]
fn dns_resolver_holds_only_net_admin_under_no_new_privs() {
    const NAME: &str = "dns_resolver_holds_only_net_admin_under_no_new_privs";
    if is_inner(NAME) {
        let outcome = run_resolver_scenario();
        let status = &outcome.status;
        let field = |name: &str| proc_status_field(status, name);
        assert_eq!(
            (
                field("CapPrm"),
                field("CapEff"),
                field("CapBnd"),
                field("CapInh"),
                field("CapAmb"),
                field("NoNewPrivs"),
            ),
            (
                Some(NET_ADMIN_MASK),
                Some(NET_ADMIN_MASK),
                Some(NET_ADMIN_MASK),
                Some(0),
                Some(0),
                Some(1),
            ),
            "(CapPrm, CapEff, CapBnd, CapInh, CapAmb, NoNewPrivs) of the resolver:\n{status}"
        );
        // Confined, it still does its job.
        assert!(outcome.admitted, "{}", outcome.listed);
        return;
    }
    run_outer(NAME, Planting::None, Mapping::Root);
}

/// The control: an allowed lookup is answered and its address lands in the
/// dynamic set; a denied one gets NXDOMAIN and admits nothing.
#[test]
fn dns_allowed_lookup_adds_the_answer_to_the_nft_set() {
    const NAME: &str = "dns_allowed_lookup_adds_the_answer_to_the_nft_set";
    if is_inner(NAME) {
        let outcome = run_resolver_scenario();
        assert!(
            outcome.answered,
            "the allowed lookup got no {ANSWER} answer"
        );
        assert!(
            outcome.admitted,
            "the allowed answer {ANSWER} is not in the nft set: {}",
            outcome.listed
        );
        assert!(outcome.denied_nxdomain, "the denied lookup was not refused");
        return;
    }
    run_outer(NAME, Planting::None, Mapping::Root);
}

/// The production uid map makes the sandbox a non-root uid that holds its
/// namespace's capabilities, so an exec keeps `CAP_NET_ADMIN` only through
/// the ambient set (EG4). The confined resolver still admits an allowed
/// answer there: its confinement leaves the ambient raise for its `nft`
/// child working.
#[test]
fn dns_confined_resolver_admits_answers_as_a_non_root_uid() {
    const NAME: &str = "dns_confined_resolver_admits_answers_as_a_non_root_uid";
    if is_inner(NAME) {
        let outcome = run_resolver_scenario();
        let status = &outcome.status;
        assert_eq!(
            (
                proc_status_uid(status),
                proc_status_field(status, "CapEff"),
                proc_status_field(status, "NoNewPrivs"),
            ),
            (Some(SANDBOX_UID), Some(NET_ADMIN_MASK), Some(1)),
            "(Uid, CapEff, NoNewPrivs) of the resolver:\n{status}"
        );
        assert!(
            outcome.admitted,
            "the allowed answer {ANSWER} is not in the nft set: {}",
            outcome.listed
        );
        return;
    }
    run_outer(NAME, Planting::None, Mapping::NonRoot);
}

// ---------------------------------------------------------------------------
// The calls into the code under test.
// ---------------------------------------------------------------------------

/// The helpers the outer process passed down.
fn inner_helpers() -> NetworkHelpers {
    let helper = |which: NetworkHelper| {
        let (_, variable) = HELPER_ENV.iter().find(|(helper, _)| *helper == which)?;
        let path = std::env::var_os(variable).filter(|path| !path.is_empty())?;
        Some(TrustedHelper::unchecked(which, PathBuf::from(path)))
    };
    NetworkHelpers {
        ip: helper(NetworkHelper::Ip),
        nft: helper(NetworkHelper::Nft),
        slirp4netns: helper(NetworkHelper::Slirp4netns),
    }
}

/// Resolve each helper as a launch does, over `path`, in the outer process
/// (the initial user namespace, where ownership reads as on the host).
fn resolve_helpers_as_a_launch_does(path: &OsString) -> NetworkHelpers {
    let search = HelperSearch::for_launcher(Some(path));
    let found = |helper: NetworkHelper| search.find(helper).ok();
    NetworkHelpers {
        ip: found(NetworkHelper::Ip),
        nft: found(NetworkHelper::Nft),
        slirp4netns: found(NetworkHelper::Slirp4netns),
    }
}

/// The helpers of `helpers`, by name and path.
fn helper_paths(helpers: &NetworkHelpers) -> [(NetworkHelper, Option<&Path>); 3] {
    fn path(found: &Option<TrustedHelper>) -> Option<&Path> {
        found.as_ref().map(TrustedHelper::path)
    }
    [
        (NetworkHelper::Ip, path(&helpers.ip)),
        (NetworkHelper::Nft, path(&helpers.nft)),
        (NetworkHelper::Slirp4netns, path(&helpers.slirp4netns)),
    ]
}

fn resolver_config(bind_addr: SocketAddr, upstream: SocketAddr, nft: &Path) -> ResolverConfig {
    ResolverConfig {
        bind_addr,
        upstream,
        allow_hosts: vec![ALLOWED.to_string()],
        min_ttl_secs: 60,
        control_fd: None,
        nft: nft.to_path_buf(),
    }
}

/// The setup's `ip link set lo up`.
fn setup_loopback(manager: &ProcessManager, helpers: &NetworkHelpers) -> crate::Result<()> {
    manager.setup_network_isolation(helpers)
}

/// The setup's `nft -f -`.
fn setup_ruleset(
    manager: &ProcessManager,
    helpers: &NetworkHelpers,
    ruleset: &str,
) -> crate::Result<()> {
    manager.load_nft_ruleset(helpers, ruleset)
}

/// The launcher's slirp4netns, probed as a launch probes it (which runs it,
/// from its resolved path, with `--help`).
fn prepare_slirp4netns(helpers: &NetworkHelpers) -> crate::Result<super::Slirp4netns> {
    super::prepare_slirp4netns(helpers.require(NetworkHelper::Slirp4netns)?)
}

/// The launcher's slirp4netns, attached to this process's own namespaces.
fn spawn_slirp4netns(
    manager: &ProcessManager,
    slirp4netns: &super::Slirp4netns,
    net_fd: i32,
    user_fd: i32,
) -> crate::Result<std::process::Child> {
    manager.spawn_slirp4netns_with_fd(slirp4netns, nix::unistd::getpid(), net_fd, user_fd)
}

// ---------------------------------------------------------------------------
// The outer process.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Planting {
    /// Plant fake helpers in a directory first on the inner process's PATH.
    FirstOnPath,
    /// Plant nothing (the inner process's PATH is the test's own).
    None,
}

/// Who the inner process is in its user namespace. Either way it holds the
/// namespace's capabilities, as the sandbox's setup does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mapping {
    /// The namespace's root (`--map-root-user`).
    Root,
    /// [`SANDBOX_UID`], keeping the capabilities through an ambient set
    /// (`--map-user --keep-caps`), as the production uid map's sandbox keeps
    /// them without an exec.
    NonRoot,
}

impl Mapping {
    /// The `unshare` arguments that create the namespaces, up to `--`.
    fn unshare_args(self) -> Vec<String> {
        let user = match self {
            Self::Root => vec!["--map-root-user".to_string()],
            Self::NonRoot => vec![
                format!("--map-user={SANDBOX_UID}"),
                format!("--map-group={SANDBOX_UID}"),
                "--keep-caps".to_string(),
            ],
        };
        let mut args = vec!["--user".to_string()];
        args.extend(user);
        args.extend(["--net".to_string(), "--".to_string()]);
        args
    }

    /// Why a test with this mapping cannot run, when `unshare` refuses it.
    const fn unavailable(self) -> &'static str {
        match self {
            Self::Root => {
                "`unshare --user --map-root-user --net` is unavailable (util-linux or user \
                 namespaces)"
            }
            Self::NonRoot => {
                "`unshare --user --map-user --keep-caps --net` is unavailable (util-linux \
                 older than 2.38, or user namespaces)"
            }
        }
    }
}

fn is_inner(name: &str) -> bool {
    std::env::var_os(INNER_ENV).is_some_and(|value| value == name)
}

/// Plant (or not), resolve the helpers as a launch does, run the inner
/// process and fail with its output if it failed.
fn run_outer(name: &str, planting: Planting, mapping: Mapping) {
    let mut log = TestLog::new(name);
    if !can_unshare(mapping) {
        log.record(format_args!("SKIPPED: {}", mapping.unavailable()));
        ci_skip_tracker::skip_void!(mapping.unavailable());
    }

    let planted = (planting == Planting::FirstOnPath).then(plant_helpers);
    let mut path: Vec<PathBuf> = planted.iter().map(|p| p.dir.path().to_path_buf()).collect();
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(path).expect("join PATH");

    let helpers = resolve_helpers_as_a_launch_does(&path);
    log.record(format_args!("PATH: {}", path.to_string_lossy()));
    log.record(format_args!("resolved helpers: {helpers:?}"));
    if helpers.nft.is_none() {
        const NO_NFT: &str = "no nft reached through root-controlled entries";
        log.record(format_args!("SKIPPED: {NO_NFT}"));
        ci_skip_tracker::skip_void!(NO_NFT);
    }

    let exe = std::env::current_exe().expect("the test binary");
    let module = module_path!().split_once("::").map_or(module_path!(), |(_, m)| m);
    let mut command = std::process::Command::new("unshare");
    command
        .args(mapping.unshare_args())
        .arg(&exe)
        .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
        .args(["--test-threads", "1"])
        .env(INNER_ENV, name)
        .env("PATH", &path);
    for ((helper, variable), (resolved, found)) in HELPER_ENV.iter().zip(helper_paths(&helpers)) {
        debug_assert_eq!(*helper, resolved);
        command.env(variable, found.map(Path::as_os_str).unwrap_or_default());
    }
    if let Some(planted) = &planted {
        command.env(MARKER_ENV, &planted.marker);
    }
    let output = command.reliable_output().expect("run the inner test under unshare");
    log.record(format_args!("inner status: {}", output.status));
    log.record(format_args!(
        "inner stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    ));
    log.record(format_args!(
        "inner stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    ));
    let planted_ran = planted.as_ref().and_then(|p| std::fs::read_to_string(&p.marker).ok());
    log.record(format_args!("planted helpers ran: {planted_ran:?}"));
    let not_run = planted
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p.marker.with_file_name(NOT_RUN_FILE)).ok());
    if let Some(not_run) = &not_run {
        log.record(format_args!("NOT RUN: {not_run}"));
        ci_skip_tracker::record_skipped_test(name, &format!("NOT RUN: {not_run}"));
    }
    // Show the decisive lines of the inner run inline; the full output is in
    // the log, whose path the log prints on failure.
    let tail = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(25)..].join("\n")
    };
    assert!(
        output.status.success(),
        "the inner run failed ({}):\n{}\n{}",
        output.status,
        tail(&output.stdout),
        tail(&output.stderr)
    );
    assert_eq!(planted_ran, None, "a planted helper ran");
    if let Some(planted) = &planted {
        for (helper, found) in helper_paths(&helpers) {
            assert!(
                !found.is_some_and(|found| found.starts_with(planted.dir.path())),
                "{} resolved to the planted {found:?}",
                helper.name()
            );
        }
    }
    // `--exact` on a renamed test would run nothing and pass.
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the inner run did not run the test"
    );
}

/// Whether `unshare` can give this process new user and network namespaces
/// with `mapping`.
fn can_unshare(mapping: Mapping) -> bool {
    std::process::Command::new("unshare")
        .args(mapping.unshare_args())
        .arg("true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The planted helpers: a directory the agent owns, and the marker file they
/// append to when run.
struct Planted {
    dir: tempfile::TempDir,
    _marker_dir: tempfile::TempDir,
    marker: PathBuf,
}

fn plant_helpers() -> Planted {
    let dir = tempfile::tempdir().expect("planted directory");
    let marker_dir = tempfile::tempdir().expect("marker directory");
    // Whoever runs a planted helper (the inner namespace's root) can write it.
    std::fs::set_permissions(marker_dir.path(), std::fs::Permissions::from_mode(0o777))
        .expect("chmod the marker directory");
    let marker = marker_dir.path().join("planted-helpers-ran");
    for name in ["ip", "nft", "slirp4netns"] {
        let path = dir.path().join(name);
        let script = format!(
            "#!/bin/sh\necho \"planted {name} ran: $*\" >> '{}'\nexit 0\n",
            marker.display()
        );
        std::fs::write(&path, script).expect("plant a helper");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod a planted helper");
        if nix::unistd::geteuid().is_root() {
            std::os::unix::fs::chown(&path, Some(AGENT_UID), Some(AGENT_UID)).expect("chown");
        }
    }
    if nix::unistd::geteuid().is_root() {
        // The agent's own directory, as `~/.local/bin` is.
        std::os::unix::fs::chown(dir.path(), Some(AGENT_UID), Some(AGENT_UID)).expect("chown");
    }
    Planted {
        dir,
        _marker_dir: marker_dir,
        marker,
    }
}

// ---------------------------------------------------------------------------
// The inner process: root of a new user and network namespace.
// ---------------------------------------------------------------------------

/// What one resolver run observed.
struct ResolverOutcome {
    /// The allowed lookup was answered with [`ANSWER`].
    answered: bool,
    /// `nft list set` of the IPv4 dynamic set.
    listed: String,
    /// [`ANSWER`] is in that set.
    admitted: bool,
    /// A denied lookup got NXDOMAIN.
    denied_nxdomain: bool,
    /// The resolver's `/proc/<pid>/status`, read once it was ready.
    status: String,
    /// What the planted helpers wrote, if any ran.
    planted_ran: Option<String>,
}

/// Install the dynamic ruleset, start the resolver through the setup's own
/// `spawn_filtering_resolver`, look up an allowed and a denied name, and
/// report what happened.
fn run_resolver_scenario() -> ResolverOutcome {
    bring_loopback_up_without_ip();
    let helpers = inner_helpers();
    let nft = helpers.nft.clone().expect("the outer process resolved nft");

    let upstream = spawn_stub_upstream();
    // The ruleset the dynamic egress setup installs, loaded directly with the
    // resolved nft, so that only the resolver's own nft calls are under test.
    run_nft(
        nft.path(),
        &["-f", "-"],
        Some(&dns_filter::build_dynamic_egress_nft_ruleset(
            upstream,
            RESOLVER_FW_MARK,
            &[],
        )),
    )
    .expect("install the dynamic egress ruleset");

    let bind_addr = free_loopback_udp_addr();
    let manager = ProcessManager::with_config(ProcessConfig {
        command: vec!["true".to_string()],
        ..Default::default()
    });
    manager
        .spawn_filtering_resolver(resolver_config(bind_addr, upstream, nft.path()))
        .expect("the resolver starts");
    let resolver = KillOnDrop(only_live_child().expect("the resolver process"));
    let status = std::fs::read_to_string(format!("/proc/{}/status", resolver.0))
        .expect("the resolver's status");

    let answered = lookup(bind_addr, 0x5151, ALLOWED)
        .is_some_and(|reply| reply.ends_with(&ANSWER.octets()) && reply[3] & 0x0f == 0);
    let denied_nxdomain =
        lookup(bind_addr, 0x5252, "denied.test").is_some_and(|reply| reply[3] & 0x0f == 3);
    let listed = run_nft(
        nft.path(),
        &["list", "set", "inet", NFT_TABLE, NFT_SET_V4],
        None,
    )
    .unwrap_or_else(|e| e);
    let admitted = listed.contains(&ANSWER.to_string());
    let planted_ran = std::env::var_os(MARKER_ENV).and_then(|m| std::fs::read_to_string(m).ok());
    drop(resolver);
    ResolverOutcome {
        answered,
        listed,
        admitted,
        denied_nxdomain,
        status,
        planted_ran,
    }
}

/// Run the setup's helper steps with the resolved helpers, then check that no
/// planted helper ran. A helper the outer process did not find is reported
/// as not run.
fn run_setup_scenario() {
    let helpers = inner_helpers();
    let manager = ProcessManager::with_config(ProcessConfig {
        command: vec!["true".to_string()],
        ..Default::default()
    });
    let mut not_run = Vec::new();

    if helpers.ip.is_some() {
        setup_loopback(&manager, &helpers).expect("`ip link set lo up` with the resolved ip");
    } else {
        not_run.push("ip");
        bring_loopback_up_without_ip();
    }

    setup_ruleset(
        &manager,
        &helpers,
        &dns_filter::build_dynamic_egress_nft_ruleset(
            "127.0.0.1:53".parse().expect("addr"),
            RESOLVER_FW_MARK,
            &[],
        ),
    )
    .expect("`nft -f -` with the resolved nft");

    if helpers.slirp4netns.is_some() {
        let net = std::fs::File::open("/proc/self/ns/net").expect("netns fd");
        let user = std::fs::File::open("/proc/self/ns/user").expect("userns fd");
        use std::os::fd::AsRawFd as _;
        // Whether slirp4netns can attach here does not matter: that it was
        // executed, and which program was, does. A launch runs it twice, from
        // its resolved path: the probe (`--help`), which must succeed, then
        // the spawn, which waits until it reports its network ready and
        // stops it if it does not (it cannot create `tap0` without
        // `/dev/net/tun`). The anchor it runs on must work here either way.
        let slirp4netns =
            prepare_slirp4netns(&helpers).expect("slirp4netns is probed from its resolved path");
        match spawn_slirp4netns(&manager, &slirp4netns, net.as_raw_fd(), user.as_raw_fd()) {
            Ok(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Err(e) => assert!(
                !e.to_string().contains("anchor process"),
                "slirp4netns's anchor failed in the namespaces it attaches to: {e}"
            ),
        }
    } else {
        not_run.push("slirp4netns");
    }

    let planted_ran = std::env::var_os(MARKER_ENV).and_then(|m| std::fs::read_to_string(m).ok());
    assert_eq!(
        planted_ran, None,
        "the setup ran a planted helper from PATH"
    );
    if !not_run.is_empty() {
        // The outer process records it, in the test's log and as a skip.
        let marker = PathBuf::from(std::env::var_os(MARKER_ENV).expect("the marker path"));
        std::fs::write(
            marker.with_file_name(NOT_RUN_FILE),
            format!("{not_run:?} (not found in a root-controlled location)"),
        )
        .expect("write the parts that did not run");
    }
}

/// Bring the namespace's loopback up with `SIOCSIFFLAGS`, as `ip link set lo
/// up` does, for scenarios that test something else than `ip`.
/// See <https://man7.org/linux/man-pages/man7/netdevice.7.html>.
fn bring_loopback_up_without_ip() {
    use nix::libc;
    // SAFETY: a plain socket; the descriptor is closed below.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
    // SAFETY: `ifreq` is plain data; all-zero is a valid value.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    for (slot, byte) in request.ifr_name.iter_mut().zip(b"lo\0") {
        *slot = *byte as libc::c_char;
    }
    // SAFETY: SIOCGIFFLAGS/SIOCSIFFLAGS read and write `request`, a valid
    // `ifreq` naming `lo`; `ifru_flags` is the member they use.
    unsafe {
        assert_eq!(
            libc::ioctl(fd, libc::SIOCGIFFLAGS, &mut request),
            0,
            "SIOCGIFFLAGS: {}",
            std::io::Error::last_os_error()
        );
        request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
        assert_eq!(
            libc::ioctl(fd, libc::SIOCSIFFLAGS, &request),
            0,
            "SIOCSIFFLAGS: {}",
            std::io::Error::last_os_error()
        );
        libc::close(fd);
    }
}

/// A stub upstream resolver on loopback that answers every query with
/// [`ANSWER`] (TTL 300), for as long as this process lives.
fn spawn_stub_upstream() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind the stub upstream");
    let addr = socket.local_addr().expect("stub upstream address");
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok((len, from)) = socket.recv_from(&mut buf) {
            let query = &buf[..len];
            if query.len() < 12 {
                continue;
            }
            let mut reply = query.to_vec();
            // QR + RD + RA, NOERROR; one answer.
            reply[2] = 0x81;
            reply[3] = 0x80;
            reply[6] = 0;
            reply[7] = 1;
            // Name: a pointer to the question (offset 12); A, IN, TTL 300,
            // four bytes of address.
            reply.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0x01, 0x2c, 0, 4]);
            reply.extend(ANSWER.octets());
            let _ = socket.send_to(&reply, from);
        }
    });
    addr
}

/// A loopback UDP address nothing listens on (this namespace is private, so
/// the port stays free until the resolver binds it).
fn free_loopback_udp_addr() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind an ephemeral port");
    socket.local_addr().expect("ephemeral address")
}

/// Send an A query for `name` to `server` and return the reply.
fn lookup(server: SocketAddr, id: u16, name: &str) -> Option<Vec<u8>> {
    let mut query = id.to_be_bytes().to_vec();
    // RD; one question.
    query.extend([0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        query.push(label.len() as u8);
        query.extend(label.as_bytes());
    }
    query.extend([0, 0, 1, 0, 1]);
    let socket = UdpSocket::bind("127.0.0.1:0").ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    socket.send_to(&query, server).ok()?;
    let mut buf = [0u8; 512];
    let (len, _) = socket.recv_from(&mut buf).ok()?;
    (len >= 12 && buf[..2] == id.to_be_bytes()).then(|| buf[..len].to_vec())
}

/// Run the `nft` at `nft` with `args` (and `stdin`), returning its stdout or
/// a description of its failure.
fn run_nft(nft: &Path, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
    use std::io::Write as _;
    let mut child = std::process::Command::new(nft)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", nft.display()))?;
    let mut input = child.stdin.take().expect("piped stdin");
    if let Some(text) = stdin {
        input
            .write_all(text.as_bytes())
            .map_err(|e| format!("write the ruleset: {e}"))?;
    }
    drop(input);
    let output = child.reliable_wait_with_output().map_err(|e| format!("wait for nft: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "nft {args:?} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// The one live child of this process: the resolver that
/// `spawn_filtering_resolver` forked (every helper it ran has been reaped).
fn only_live_child() -> Option<i32> {
    let me = std::process::id().to_string();
    let mut children = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // `pid (comm) state ppid ...`; comm may hold spaces and parentheses.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.get(1) == Some(&me.as_str()) && !matches!(fields.first(), Some(&"Z" | &"X")) {
            children.push(pid);
        }
    }
    (children.len() == 1).then(|| children[0])
}

/// The real uid (the first of the four) on the `Uid:` line of a
/// `/proc/<pid>/status`.
fn proc_status_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// A `Cap*:` (hexadecimal) or `NoNewPrivs:` (decimal) field of a
/// `/proc/<pid>/status`.
fn proc_status_field(status: &str, name: &str) -> Option<u64> {
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?
        .trim();
    if name.starts_with("Cap") {
        u64::from_str_radix(value, 16).ok()
    } else {
        value.parse().ok()
    }
}

/// Kills and reaps the process with this PID when dropped.
struct KillOnDrop(i32);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // SAFETY: plain kill(2) of our own child, by PID.
        unsafe { nix::libc::kill(self.0, nix::libc::SIGKILL) };
        let _ = nix::sys::wait::waitpid(nix::unistd::Pid::from_raw(self.0), None);
    }
}
