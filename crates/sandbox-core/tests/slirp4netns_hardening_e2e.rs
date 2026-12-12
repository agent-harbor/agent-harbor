// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! slirp4netns runs on the HOST and parses every packet the sandboxed
//! workload sends, so a memory-safety bug in libslirp is host code execution
//! unless slirp4netns confines itself (`--enable-sandbox`: its own mount
//! namespace holding only `/etc` and `/run`, capabilities dropped;
//! `--enable-seccomp`: a filter that kills `execve`, `ptrace`, `mount`,
//! `setns`, `unshare`, ...). These tests launch real sandboxes (user, mount,
//! PID and network namespaces) that ask for internet access, and check how the
//! launch runs slirp4netns:
//!
//! - it probes the binary's `--help` before it runs it;
//! - it refuses a slirp4netns whose `--help` lacks either option
//!   (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10: a session without
//!   its seccomp layer "fails to launch rather than running unfiltered";
//!   agent-harbor#647: a network setup that cannot be honoured refuses the
//!   launch instead of warning);
//! - it passes both options;
//! - it never runs a `slirp4netns` found through a relative `PATH` entry,
//!   which resolves against the launcher's working directory (possibly a
//!   workspace the workload writes): the binary is named by absolute path;
//! - a slirp4netns that supports both is accepted and the command runs (the
//!   control);
//! - a slirp4netns whose libslirp is older than the floor (4.6.0), or that
//!   does not report it, is refused (audit #465);
//! - from inside the confinement the launch gives slirp4netns, a Unix socket
//!   of the host (by path or abstract) cannot be reached, and a socket the
//!   launcher left inheritable is not inherited, while Internet sockets work
//!   (audit #464);
//! - from inside that confinement, TCP and UDP to the host's loopback, to the
//!   cloud metadata service and to the host's LAN fail and arrive nowhere,
//!   while a public address is reached (audit #464, the host-reach broker);
//! - with the real slirp4netns, the running process has its own mount
//!   namespace and two stacked seccomp filters (the launch's and its own),
//!   the sandbox has its `tap0` uplink, the workload's TCP connection to a
//!   public address arrives through slirp4netns (the control of #464), and
//!   its connection to another host of the LAN does not; a root launch's
//!   slirp4netns runs as nobody, never as root, with no supplementary group
//!   and no ambient capability left, and dies with its launcher when that is
//!   killed (audit #561).
//!
//! All but the last two use a fake `slirp4netns`, a shell script that records how
//! it was run and reports ready on `--ready-fd` when given one. A launch runs
//! only helpers it reaches through root-controlled entries, so these skip
//! unless the fixtures are root's (run as root); a root launch runs the fake
//! as nobody, like the real one (#561), so the files it writes are made
//! writable to nobody, and its directories readable. The last two need the
//! real slirp4netns (with both options) and `/dev/net/tun`, and skip without
//! them. The two that reach other hosts run in a test network of their own
//! ([`in_test_network`], `support/test_network.rs`: two network namespaces
//! joined by a veth pair), which
//! needs root; they skip without it, and leave out its IPv6 half on a kernel
//! without IPv6. All need `ip` (the sandbox's loopback) and user namespaces.
//!
//! The helpers they need are this test binary, run as the test that hosts
//! the helper's role with that role's variable set ([`FAKE_READY_ROLE`],
//! [`REACH_PROBE_ROLE`], [`GUEST_CONNECT`], [`OWNER_DEATH_LAUNCHER`]). A
//! role is played before the test makes its scratch user environment
//! (`support/scratch_user_env.rs`), which the roles that run as slirp4netns
//! or in the sandbox could not make; only the killed launcher launches, in
//! the scratch home of the test that spawned it. So every test function here
//! is a check, and makes a scratch user environment before it launches, as
//! `src/tests.rs` checks of every integration test that can launch one.
//!
//! `PATH` and the working directory are process-wide, so every test holds
//! [`ENV_LOCK`] while it changes them and launches.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;
#[path = "support/test_network.rs"]
mod test_network;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use ci_skip_tracker::skip_void;
use sandbox_core::NamespaceConfig;
use sandbox_core::process::{EgressNetwork, ProcessConfig, ProcessManager};

/// Serialises the tests of this binary: each changes `PATH` (and one the
/// working directory) of the whole process for its launch.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// The `--help` text of slirp4netns v1.3.8, cut to the options that matter
/// here, with or without the two hardening options (an older slirp4netns,
/// before v0.4.0, lists neither).
fn help_text(enable_sandbox: bool, enable_seccomp: bool) -> String {
    let mut help = String::from(
        "Usage: slirp4netns [OPTION]... PID|PATH|FD [TAPNAME]\n\
         User-mode networking for unprivileged network namespaces.\n\n\
         -c, --configure          bring up the interface\n\
         -r, --ready-fd=FD        specify the FD to write to when the network is configured\n\
         -m, --mtu=MTU            specify MTU (default=1500, max=65521)\n\
         --disable-host-loopback  prohibit connecting to 127.0.0.1:* on the host namespace\n\
         --userns-path=PATH\t specify user namespace path\n",
    );
    if enable_sandbox {
        help.push_str(
            "--enable-sandbox         create a new mount namespace (and drop all caps except \
             CAP_NET_BIND_SERVICE if running as the root)\n",
        );
    }
    if enable_seccomp {
        help.push_str("--enable-seccomp         enable seccomp to limit syscalls (experimental)\n");
    }
    help
}

/// What slirp4netns v1.3.8 prints for `--version`, with `libslirp` as its
/// library's version, or without that line (slirp4netns before v1.0.0).
fn version_text(libslirp: Option<&str>) -> String {
    let mut version = String::from("slirp4netns version 1.3.8\ncommit: 1326659\n");
    if let Some(libslirp) = libslirp {
        version.push_str(&format!(
            "libslirp: {libslirp}\nSLIRP_CONFIG_VERSION_MAX: 6\nlibseccomp: 2.5.5\n"
        ));
    }
    version
}

/// A fake `slirp4netns` in a directory of its own. It appends `probe` to
/// `invocations.log` beside it when run with `--help`, and prints the help
/// text, and `version` when run with `--version`, printing the version text
/// (libslirp 4.9.8 unless [`Self::with_version`] changes it). Any other run
/// appends `run <arguments>`, runs the `probe` script beside it if a test put
/// one there, writes `1` to the descriptor `--ready-fd` names (when it names
/// one; through this test binary, in the role [`FAKE_READY_ROLE`] names:
/// `dash` redirects single-digit descriptors only, and reopening the pipe
/// through `/proc/self/fd` is refused to nobody, which a root launch runs it
/// as, as the pipe is root's), and sleeps until the launch stops it, like a
/// slirp4netns serving the sandbox.
struct FakeSlirp4netns {
    dir: PathBuf,
}

impl FakeSlirp4netns {
    fn new(dir: &Path, help: &str) -> Self {
        std::fs::create_dir_all(dir).expect("fake slirp4netns dir");
        std::fs::write(dir.join("help.txt"), help).expect("fake help text");
        std::fs::write(dir.join("version.txt"), version_text(Some("4.9.8")))
            .expect("fake version text");
        // Its directory is written into it: a launch runs a helper with
        // `argv[0]` set to its bare name, so `$0` does not lead back here.
        // Written by `write_executable`, so it can run at once (no `ETXTBSY`
        // from a fork on another thread while it is open for writing).
        let here = dir.to_str().expect("UTF-8 fixture path");
        assert!(!here.contains('\''), "{here}");
        let exe = std::env::current_exe().expect("this test binary");
        let exe = exe.to_str().expect("UTF-8 test binary path").to_string();
        assert!(!exe.contains('\''), "{exe}");
        // Nobody (a root launch's slirp4netns, #561) reads it and appends.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
            .expect("fake slirp4netns dir mode");
        writable_by_nobody(&dir.join("invocations.log"));
        ah_test_process_tree::write_executable(
            dir.join("slirp4netns"),
            r#"#!/bin/sh
here='@HERE@'
if [ "$1" = "--help" ]; then
    echo probe >> "$here/invocations.log"
    cat "$here/help.txt"
    exit 0
fi
if [ "$1" = "--version" ]; then
    echo version >> "$here/invocations.log"
    cat "$here/version.txt"
    exit 0
fi
echo "run $*" >> "$here/invocations.log"
if [ -x "$here/probe" ]; then "$here/probe"; fi
prev=
for arg in "$@"; do
    if [ "$prev" = "--ready-fd" ]; then
        env @READY@="$arg" '@EXE@' --exact @ROLE@ --nocapture \
            --test-threads=1 >/dev/null 2>&1
    fi
    prev=$arg
done
exec sleep 60
"#
            .replace("@HERE@", here)
            .replace("@READY@", FAKE_READY_FD)
            .replace("@ROLE@", FAKE_READY_ROLE)
            .replace("@EXE@", &exe),
        )
        .expect("fake slirp4netns");
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// Make `--version` report `libslirp` (or no libslirp line).
    fn with_version(self, libslirp: Option<&str>) -> Self {
        std::fs::write(self.dir.join("version.txt"), version_text(libslirp))
            .expect("fake version text");
        self
    }

    /// Run [`reach_probe`] (this test binary, in the role
    /// [`REACH_PROBE_ROLE`] names) as slirp4netns, before it reports ready,
    /// against the given host sockets; it writes its report to `report`.
    fn with_reach_probe(self, report: &Path, unix_path: &Path, abstract_name: &str) -> Self {
        self.with_reach_probe_of(report, unix_path, abstract_name, "")
    }

    /// [`Self::with_reach_probe`], and the probe also tries `inet_targets`
    /// (see [`REACH_PROBE_INET`]).
    fn with_reach_probe_of(
        self,
        report: &Path,
        unix_path: &Path,
        abstract_name: &str,
        inet_targets: &str,
    ) -> Self {
        let exe = std::env::current_exe().expect("this test binary");
        assert!(!inet_targets.contains('\''), "{inet_targets}");
        // The probe runs as nobody on a root launch (#561).
        writable_by_nobody(report);
        ah_test_process_tree::write_executable(
            self.dir.join("probe"),
            format!(
                "#!/bin/sh\nexec env {REACH_PROBE_REPORT}='{}' {REACH_PROBE_UNIX}='{}' \
                 {REACH_PROBE_ABSTRACT}='{abstract_name}' {REACH_PROBE_INET}='{inet_targets}' \
                 '{}' --exact {REACH_PROBE_ROLE} --nocapture --test-threads=1 \
                 >/dev/null 2>&1\n",
                report.display(),
                unix_path.display(),
                exe.display()
            ),
        )
        .expect("reach probe script");
        self
    }

    /// The lines of `invocations.log`, in order (empty when never run).
    fn invocations(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("invocations.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The arguments of the run that served the launch, if there was one.
    fn served_run(&self) -> Option<String> {
        self.invocations()
            .into_iter()
            .find_map(|line| line.strip_prefix("run ").map(str::to_string))
    }
}

/// Sets `PATH` (and, optionally, the working directory) of this process
/// until dropped, then restores them.
struct ProcessEnv {
    path: Option<OsString>,
    cwd: PathBuf,
}

impl ProcessEnv {
    fn set(path: &OsStr, cwd: Option<&Path>) -> Self {
        let saved = Self {
            path: std::env::var_os("PATH"),
            cwd: std::env::current_dir().expect("current dir"),
        };
        // SAFETY: the caller holds ENV_LOCK, the only test thread of this
        // binary that changes or reads the environment meanwhile.
        unsafe { std::env::set_var("PATH", path) };
        if let Some(cwd) = cwd {
            std::env::set_current_dir(cwd).expect("enter the working directory");
        }
        saved
    }
}

impl Drop for ProcessEnv {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        match &self.path {
            Some(path) => unsafe { std::env::set_var("PATH", path) },
            None => unsafe { std::env::remove_var("PATH") },
        }
        let _ = std::env::set_current_dir(&self.cwd);
    }
}

/// `dirs` in front of this process's `PATH`.
fn path_with(dirs: &[&Path]) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut entries: Vec<PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    entries.extend(std::env::split_paths(&inherited));
    std::env::join_paths(entries).expect("join PATH")
}

/// Whether an executable `name` is in an absolute directory of `PATH`.
fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Whether a launch would run a helper from `dir`: root owns `dir` and every
/// directory above it, and nobody else may write them (a group-writable one
/// only with the sticky bit). A launch looks helpers up through such entries
/// only (`network_helpers` in sandbox-core), so a fake works only in a
/// fixture root made, in a tree root controls.
fn root_controlled(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    dir.ancestors().all(|entry| {
        std::fs::symlink_metadata(entry).is_ok_and(|meta| {
            let mode = meta.mode();
            meta.uid() == 0
                && !meta.file_type().is_symlink()
                && mode & 0o002 == 0
                && (mode & 0o020 == 0 || mode & 0o1000 != 0)
        })
    })
}

/// A fresh fixture directory for one test, under the sandbox-core fixture
/// base (not `/tmp`, which the sandbox replaces with its own). Others may
/// read it: a root launch runs slirp4netns, or the fake, as nobody (#561).
fn fixture(label: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix(&format!("slirp-{label}-"))
        .tempdir_in(scratch_user_env::fixture_base())
        .expect("fixture dir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))
        .expect("fixture dir mode");
    dir
}

/// Create `path`, empty, writable by anyone: a root launch runs slirp4netns,
/// or the fake, as nobody (#561), which writes the fixture's files without
/// the fixture's directories being writable to it (a launch runs helpers
/// only from directories root controls; see [`root_controlled`]).
fn writable_by_nobody(path: &Path) {
    std::fs::write(path, b"").expect("fixture file");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))
        .expect("fixture file mode");
}

/// Launch `command` in a sandbox with its own user, mount, PID and network
/// namespaces that asks for internet access, with the workload's `PATH` set
/// to the launcher's.
fn launch_with_internet(command: &[&str]) -> Result<(), String> {
    internet_launch(command).exec_as_pid1().map_err(|e| e.to_string())
}

/// The launch of [`launch_with_internet`], to run.
fn internet_launch(command: &[&str]) -> ProcessManager {
    let config = ProcessConfig {
        command: command.iter().map(|s| s.to_string()).collect(),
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
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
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
    ProcessManager::with_config(config).with_namespace_config(namespaces)
}

/// A network namespace launch brings its loopback up with `ip`.
fn ip_available() -> bool {
    on_path("ip").is_some()
}

/// A launch with a slirp4netns that supports both options, through a fake
/// first on `PATH`: returns the fake and the launch's outcome.
fn launch_with_hardened_fake(
    label: &str,
) -> (tempfile::TempDir, FakeSlirp4netns, Result<(), String>) {
    let fixture = fixture(label);
    let fake = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(true, true));
    let _env = ProcessEnv::set(&path_with(&[&fake.dir]), None);
    let outcome = launch_with_internet(&["true"]);
    (fixture, fake, outcome)
}

/// Whether a launch would trust a fake in a fresh fixture of this run.
fn fixtures_root_controlled() -> bool {
    root_controlled(fixture("probe-root").path())
}

/// The launch reads the installed slirp4netns's `--help` before it runs it.
#[test]
fn slirp4netns_is_probed_with_help_before_the_launch_runs_it() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    let (_fixture, fake, outcome) = launch_with_hardened_fake("probe");
    outcome.expect("a launch with a slirp4netns that supports both options runs");
    let invocations = fake.invocations();
    assert_eq!(
        invocations.first().map(String::as_str),
        Some("probe"),
        "slirp4netns must be probed with --help before it serves the launch: {invocations:?}"
    );
    assert!(
        invocations.iter().skip(1).any(|line| line.starts_with("run ")),
        "the probed slirp4netns then serves the launch: {invocations:?}"
    );
}

/// The slirp4netns that serves the launch runs with `--enable-sandbox`.
#[test]
fn slirp4netns_runs_with_enable_sandbox() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    let (_fixture, fake, outcome) = launch_with_hardened_fake("sandbox");
    outcome.expect("a launch with a slirp4netns that supports both options runs");
    let run = fake.served_run().expect("slirp4netns served the launch");
    assert!(
        run.split_whitespace().any(|arg| arg == "--enable-sandbox"),
        "slirp4netns ran without --enable-sandbox: {run}"
    );
}

/// The slirp4netns that serves the launch runs with `--enable-seccomp`.
#[test]
fn slirp4netns_runs_with_enable_seccomp() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    let (_fixture, fake, outcome) = launch_with_hardened_fake("seccomp");
    outcome.expect("a launch with a slirp4netns that supports both options runs");
    let run = fake.served_run().expect("slirp4netns served the launch");
    assert!(
        run.split_whitespace().any(|arg| arg == "--enable-seccomp"),
        "slirp4netns ran without --enable-seccomp: {run}"
    );
}

/// A slirp4netns that cannot confine itself is refused: the launch fails
/// before the command runs, naming what is missing, and the binary is never
/// run for the sandbox.
#[test]
fn slirp4netns_without_the_hardening_options_refuses_the_launch() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    for (label, sandbox, seccomp, missing) in [
        (
            "old",
            false,
            false,
            vec!["--enable-sandbox", "--enable-seccomp"],
        ),
        ("noseccomp", true, false, vec!["--enable-seccomp"]),
        ("nosandbox", false, true, vec!["--enable-sandbox"]),
    ] {
        let fixture = fixture(label);
        let fake = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(sandbox, seccomp));
        let marker = fixture.path().join("command-ran");
        let outcome = {
            let _env = ProcessEnv::set(&path_with(&[&fake.dir]), None);
            launch_with_internet(&["sh", "-c", &format!("echo ran > {}", marker.display())])
        };
        let err = outcome.expect_err(&format!(
            "{label}: a slirp4netns without {missing:?} must refuse the launch"
        ));
        assert!(err.contains("refusing"), "{label}: {err}");
        for option in &missing {
            assert!(
                err.contains(option),
                "{label}: the refusal names {option}: {err}"
            );
        }
        assert!(
            !marker.exists(),
            "{label}: the command must not run when the launch is refused"
        );
        assert_eq!(
            fake.served_run(),
            None,
            "{label}: a refused slirp4netns must never serve the sandbox: {:?}",
            fake.invocations()
        );
    }
}

/// A relative `PATH` entry (here `rel`, resolved against the working
/// directory) is never used to find slirp4netns, even when it comes first:
/// the launch runs the binary of an absolute directory, by absolute path.
#[test]
fn slirp4netns_is_never_taken_from_a_relative_path_entry() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    let fixture = fixture("relative");
    let workspace = fixture.path().join("workspace");
    let planted = FakeSlirp4netns::new(&workspace.join("rel"), &help_text(true, true));
    let trusted = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(true, true));
    let outcome = {
        let _env = ProcessEnv::set(
            &path_with(&[Path::new("rel"), &trusted.dir]),
            Some(&workspace),
        );
        launch_with_internet(&["true"])
    };
    outcome.expect("the launch runs with the slirp4netns of the absolute PATH entry");
    assert!(
        planted.invocations().is_empty(),
        "the slirp4netns of a relative PATH entry must never run: {:?}",
        planted.invocations()
    );
    assert!(
        trusted.served_run().is_some(),
        "the slirp4netns of the absolute PATH entry serves the launch: {:?}",
        trusted.invocations()
    );
}

/// The control: a slirp4netns that supports both options is accepted, and
/// the command runs.
#[test]
fn slirp4netns_supporting_both_options_lets_the_command_run() {
    // Run by a fake slirp4netns to report ready ([`FAKE_READY_ROLE`]): it
    // launches nothing, and as nobody could make no scratch user environment.
    if let Ok(fd) = std::env::var(FAKE_READY_FD) {
        report_fake_ready(&fd);
        return;
    }
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    let fixture = fixture("control");
    let fake = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(true, true));
    let marker = fixture.path().join("command-ran");
    let outcome = {
        let _env = ProcessEnv::set(&path_with(&[&fake.dir]), None);
        launch_with_internet(&["sh", "-c", &format!("echo ran > {}", marker.display())])
    };
    outcome.expect("a launch with a slirp4netns that supports both options runs");
    assert!(marker.exists(), "the command ran");
    assert!(
        fake.served_run().is_some(),
        "slirp4netns served the launch: {:?}",
        fake.invocations()
    );
}

/// A slirp4netns whose libslirp is older than 4.6.0, the floor, or that does
/// not report it, is refused before it serves the sandbox, and the command
/// does not run (audit #465).
#[test]
fn slirp4netns_with_an_old_libslirp_refuses_the_launch() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    for (label, libslirp, expected) in [
        ("libslirp-4.5.0", Some("4.5.0"), "4.5.0"),
        ("libslirp-unreported", None, "does not report its libslirp"),
    ] {
        let fixture = fixture(label);
        let fake = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(true, true))
            .with_version(libslirp);
        let marker = fixture.path().join("command-ran");
        let outcome = {
            let _env = ProcessEnv::set(&path_with(&[&fake.dir]), None);
            launch_with_internet(&["sh", "-c", &format!("echo ran > {}", marker.display())])
        };
        let err = outcome.expect_err(&format!("{label}: the launch must be refused"));
        assert!(
            err.contains("refusing") && err.contains("4.6.0") && err.contains(expected),
            "{label}: {err}"
        );
        assert!(!marker.exists(), "{label}: the command must not run");
        assert_eq!(
            fake.served_run(),
            None,
            "{label}: a refused slirp4netns must never serve the sandbox: {:?}",
            fake.invocations()
        );
    }
}

/// The variables through which a fake slirp4netns asks this binary to probe
/// what it can reach (see [`reach_probe`]).
const REACH_PROBE_REPORT: &str = "AH_SLIRP_REACH_PROBE_REPORT";
const REACH_PROBE_UNIX: &str = "AH_SLIRP_REACH_PROBE_UNIX";
const REACH_PROBE_ABSTRACT: &str = "AH_SLIRP_REACH_PROBE_ABSTRACT";
/// `name=kind:address` targets separated by `;`, each reported as
/// `inet_<name>=`: `tcp` connects, `udp` sends a datagram to the address,
/// `udpc` connects a datagram socket to it and sends one.
const REACH_PROBE_INET: &str = "AH_SLIRP_REACH_PROBE_INET";

/// How long the probe waits for a TCP connection to a target.
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A datagram socket of `address`'s family, bound to any port.
fn udp_socket_for(address: SocketAddr) -> std::io::Result<UdpSocket> {
    match address {
        SocketAddr::V4(_) => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)),
    }
}

/// The probe's attempts on [`REACH_PROBE_INET`]'s targets, as report lines.
fn inet_attempts(targets: &str) -> Vec<String> {
    targets
        .split(';')
        .filter(|target| !target.is_empty())
        .map(|target| {
            let (name, rest) = target.split_once('=').expect("name=kind:address");
            let (kind, address) = rest.split_once(':').expect("kind:address");
            let address: SocketAddr = address.parse().expect("a socket address");
            let outcome = match kind {
                "tcp" => attempt(TcpStream::connect_timeout(&address, PROBE_CONNECT_TIMEOUT)),
                "udp" => {
                    attempt(udp_socket_for(address).and_then(|s| s.send_to(b"probe\n", address)))
                }
                "udpc" => attempt(udp_socket_for(address).and_then(|s| {
                    s.connect(address)?;
                    s.send(b"probe\n")
                })),
                other => panic!("unknown probe kind {other}"),
            };
            format!("inet_{name}={outcome}")
        })
        .collect()
}

/// How an attempt ended, as the probe reports it.
fn attempt<T>(result: std::io::Result<T>) -> String {
    match result {
        Ok(_) => "reached".to_string(),
        Err(e) => format!("errno {}", e.raw_os_error().unwrap_or(-1)),
    }
}

/// The variable that names the descriptor [`report_fake_ready`] writes `1`
/// to: a fake slirp4netns's `--ready-fd`.
const FAKE_READY_FD: &str = "AH_SLIRP_FAKE_READY_FD";

/// The test a fake slirp4netns runs this binary as, with [`FAKE_READY_FD`]
/// set, to report ready (see [`report_fake_ready`]).
const FAKE_READY_ROLE: &str = "slirp4netns_supporting_both_options_lets_the_command_run";

/// How a fake slirp4netns (see [`FakeSlirp4netns`]) reports ready: it runs
/// this binary as [`FAKE_READY_ROLE`], which writes `1` to the descriptor
/// `fd` ([`FAKE_READY_FD`]), inherited.
fn report_fake_ready(fd: &str) {
    let fd: i32 = fd.parse().expect(FAKE_READY_FD);
    // SAFETY: writes one byte of a static buffer to a descriptor this
    // process inherited.
    let written = unsafe { nix::libc::write(fd, b"1".as_ptr().cast(), 1) };
    assert_eq!(
        written,
        1,
        "write to the --ready-fd {fd}: {}",
        std::io::Error::last_os_error()
    );
}

/// The test a fake slirp4netns runs this binary as, with
/// [`REACH_PROBE_REPORT`] set, to probe what it can reach (see
/// [`reach_probe`]).
const REACH_PROBE_ROLE: &str = "slirp4netns_cannot_reach_the_hosts_unix_sockets";

/// What a fake slirp4netns runs (this binary, as [`REACH_PROBE_ROLE`]) to
/// write to `report`, from inside the confinement a launch gives
/// slirp4netns, which host sockets it can reach.
fn reach_probe(report: &OsStr) {
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
    let unix_path = std::env::var_os(REACH_PROBE_UNIX).expect(REACH_PROBE_UNIX);
    let abstract_name = std::env::var(REACH_PROBE_ABSTRACT).expect(REACH_PROBE_ABSTRACT);
    // Before this probe opens a socket of its own.
    let inherited_sockets = std::fs::read_dir("/proc/self/fd")
        .map(|fds| {
            fds.filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
                .filter(|target| target.to_string_lossy().starts_with("socket:"))
                .count()
                .to_string()
        })
        .unwrap_or_else(|e| format!("unreadable: {e}"));
    let abstract_addr =
        SocketAddr::from_abstract_name(abstract_name.as_bytes()).expect("abstract socket address");
    let seccomp = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("Seccomp:").map(|v| v.trim().to_string()))
        })
        .unwrap_or_default();
    let mut lines = vec![
        format!("inherited_sockets={inherited_sockets}"),
        format!("unix_path={}", attempt(UnixStream::connect(&unix_path))),
        format!(
            "unix_abstract={}",
            attempt(UnixStream::connect_addr(&abstract_addr))
        ),
        format!("unix_datagram_pair={}", attempt(UnixDatagram::pair())),
        format!("inet={}", attempt(std::net::UdpSocket::bind("0.0.0.0:0"))),
        format!("seccomp={seccomp}"),
    ];
    lines.extend(inet_attempts(
        &std::env::var(REACH_PROBE_INET).unwrap_or_default(),
    ));
    std::fs::write(report, lines.join("\n") + "\n").expect("reach probe report");
}

/// From inside the confinement a launch gives slirp4netns, the host's Unix
/// sockets are out of reach: one by path (as the session bus is) and one
/// abstract both fail at `socket(2)` with `EAFNOSUPPORT`, so does a datagram
/// socket pair (which could be aimed at any datagram path), and a socket the
/// launcher left inheritable is not inherited. Internet sockets, which
/// slirp4netns serves the sandbox with, still work (audit #464). The control:
/// both host sockets accept a connection from the test itself.
#[test]
fn slirp4netns_cannot_reach_the_hosts_unix_sockets() {
    use std::os::fd::AsRawFd as _;
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
    // Run by a fake slirp4netns as its reach probe ([`REACH_PROBE_ROLE`]),
    // for this test and the next: confined, and nobody on a root launch, it
    // launches nothing and could make no scratch user environment.
    if let Some(report) = std::env::var_os(REACH_PROBE_REPORT) {
        reach_probe(&report);
        return;
    }
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        skip_void!(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)"
        );
    }
    let fixture = fixture("reach");
    let unix_path = fixture.path().join("host.sock");
    let _path_listener = UnixListener::bind(&unix_path).expect("host path socket");
    let abstract_name = format!("ah-slirp-reach-{}", std::process::id());
    let abstract_addr = SocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
    let _abstract_listener = UnixListener::bind_addr(&abstract_addr).expect("host abstract socket");
    UnixStream::connect(&unix_path).expect("the control: the path socket is reachable");
    UnixStream::connect_addr(&abstract_addr).expect("the control: the abstract one too");
    // A socket a careless library of the launcher left inheritable.
    let leaked = UnixStream::connect(&unix_path).expect("leaked socket");
    // SAFETY: clears close-on-exec on a descriptor this test owns.
    assert_eq!(
        unsafe { nix::libc::fcntl(leaked.as_raw_fd(), nix::libc::F_SETFD, 0) },
        0
    );

    let report = fixture.path().join("reach.report");
    let fake = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(true, true))
        .with_reach_probe(&report, &unix_path, &abstract_name);
    let outcome = {
        let _env = ProcessEnv::set(&path_with(&[&fake.dir]), None);
        launch_with_internet(&["true"])
    };
    drop(leaked);
    outcome.expect("a launch with a slirp4netns that supports both options runs");
    let text = std::fs::read_to_string(&report).unwrap_or_else(|e| {
        panic!(
            "the reach probe wrote no report ({e}): {:?}",
            fake.invocations()
        )
    });
    let found: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
    let refused = format!("errno {}", nix::libc::EAFNOSUPPORT);
    assert_eq!(found.get("unix_path"), Some(&refused.as_str()), "{text}");
    assert_eq!(
        found.get("unix_abstract"),
        Some(&refused.as_str()),
        "{text}"
    );
    let no_pair = format!("errno {}", nix::libc::ESOCKTNOSUPPORT);
    assert_eq!(
        found.get("unix_datagram_pair"),
        Some(&no_pair.as_str()),
        "{text}"
    );
    assert_eq!(found.get("inherited_sockets"), Some(&"0"), "{text}");
    assert_eq!(
        found.get("inet"),
        Some(&"reached"),
        "Internet sockets still work: {text}"
    );
    assert_eq!(
        found.get("seccomp"),
        Some(&"2"),
        "it runs under a filter: {text}"
    );
}

// ---------------------------------------------------------------------------
// The test network (audit #464)
// ---------------------------------------------------------------------------

/// A destination of the test network: a TCP and a UDP listener on the same
/// address and port, non-blocking.
struct Destination {
    name: &'static str,
    tcp: TcpListener,
    udp: UdpSocket,
}

impl Destination {
    fn bind(name: &'static str, ip: IpAddr) -> Result<Self, String> {
        let tcp = TcpListener::bind((ip, 0)).map_err(|e| format!("bind TCP {ip}: {e}"))?;
        let port = tcp.local_addr().map_err(|e| e.to_string())?.port();
        let udp = UdpSocket::bind((ip, port)).map_err(|e| format!("bind UDP {ip}:{port}: {e}"))?;
        tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
        udp.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Self { name, tcp, udp })
    }

    fn address(&self) -> SocketAddr {
        self.tcp.local_addr().expect("listener address")
    }

    /// The connections accepted and datagrams received within `wait`.
    fn arrivals(&self, wait: Duration) -> (usize, usize) {
        let deadline = std::time::Instant::now() + wait;
        let (mut connections, mut datagrams) = (0, 0);
        let mut buf = [0u8; 64];
        loop {
            let mut idle = true;
            if self.tcp.accept().is_ok() {
                connections += 1;
                idle = false;
            }
            if self.udp.recv_from(&mut buf).is_ok() {
                datagrams += 1;
                idle = false;
            }
            if idle {
                if std::time::Instant::now() >= deadline {
                    return (connections, datagrams);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// The probe targets for this destination: TCP, UDP and connected UDP.
    fn probe_targets(&self) -> String {
        let address = self.address();
        format!(
            "{name}_tcp=tcp:{address};{name}_udp=udp:{address};{name}_udpc=udpc:{address};",
            name = self.name
        )
    }
}

/// Run `run` on a thread of its own in the host of a test network
/// (`support/test_network.rs`), where the launch it makes runs slirp4netns's
/// host side, with a [`Destination`] on the host's loopback and on each of
/// the router's addresses that stand for what a sandbox's slirp4netns must
/// not reach (another host of the LAN, in private space and in public
/// space; the cloud metadata service, IPv4 and, on a kernel with IPv6, IPv6)
/// or must reach (a public address).
fn in_test_network<R: Send>(run: impl FnOnce(&[Destination]) -> R + Send) -> Result<R, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || -> Result<R, String> {
                let network = test_network::TestNetwork::enter()?;
                let ipv6 = network.ipv6();
                let mut destinations = network.in_router(move || -> Result<_, String> {
                    let mut destinations = vec![
                        Destination::bind("lan", IpAddr::V4(test_network::LAN_PEER_V4))?,
                        Destination::bind("onlink", IpAddr::V4(test_network::ONLINK_PEER_V4))?,
                        Destination::bind("metadata", IpAddr::V4(test_network::METADATA_V4))?,
                        Destination::bind("public", IpAddr::V4(test_network::PUBLIC_V4))?,
                    ];
                    if ipv6 {
                        destinations.push(Destination::bind(
                            "metadata6",
                            IpAddr::V6(test_network::METADATA_V6),
                        )?);
                        destinations.push(Destination::bind(
                            "onlink6",
                            IpAddr::V6(test_network::ONLINK_PEER_V6),
                        )?);
                    }
                    Ok(destinations)
                })??;
                destinations.push(Destination::bind(
                    "loopback",
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                )?);
                // The control: from the host, unconfined, every destination
                // answers both TCP and UDP.
                for destination in &destinations {
                    let address = destination.address();
                    TcpStream::connect_timeout(&address, PROBE_CONNECT_TIMEOUT)
                        .map_err(|e| format!("the test network: TCP to {address}: {e}"))?;
                    udp_socket_for(address)
                        .and_then(|s| s.send_to(b"control\n", address))
                        .map_err(|e| format!("the test network: UDP to {address}: {e}"))?;
                    let arrived = destination.arrivals(Duration::from_secs(2));
                    if arrived != (1, 1) {
                        return Err(format!(
                            "the test network: {address} received {arrived:?}, not one \
                             connection and one datagram"
                        ));
                    }
                }
                Ok(run(&destinations))
            })
            .join()
            .map_err(|_| "the test network's host thread panicked".to_string())?
    })
}

/// Why a test of what a confined slirp4netns reaches on a test network
/// cannot run here, if it cannot.
fn test_network_skip_reason() -> Option<&'static str> {
    if !ip_available() {
        return Some("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    if !fixtures_root_controlled() {
        return Some(
            "the fixtures are not root-controlled, so a launch would not run a fake \
             slirp4netns from them (run as root, in a tree root controls)",
        );
    }
    if !test_network::can_make_network_namespaces() {
        return Some("this process cannot make the test network's namespaces (run as root)");
    }
    None
}

/// What this binary's reach probe reports, from inside the confinement a
/// launch gives slirp4netns (a fake that execs the probe, standing for a
/// slirp4netns a libslirp bug turned against its host), about each
/// destination of a test network ([`in_test_network`]), and what arrived at
/// each. The launch admits `admissions` to slirp4netns's host side
/// (`ProcessManager::with_host_reach_admissions`).
fn probe_test_network(
    fixture_name: &str,
    admissions: Vec<EgressNetwork>,
) -> (String, BTreeMap<&'static str, (usize, usize)>) {
    let fixture = fixture(fixture_name);
    let unix_path = fixture.path().join("host.sock");
    let report = fixture.path().join("reach.report");
    in_test_network(|destinations| {
        let targets: String = destinations.iter().map(Destination::probe_targets).collect();
        let fake = FakeSlirp4netns::new(&fixture.path().join("bin"), &help_text(true, true))
            .with_reach_probe_of(&report, &unix_path, "ah-slirp-inet-reach", &targets);
        let outcome = {
            let _env = ProcessEnv::set(&path_with(&[&fake.dir]), None);
            internet_launch(&["true"])
                .with_host_reach_admissions(admissions)
                .exec_as_pid1()
                .map_err(|e| e.to_string())
        };
        outcome.expect("a launch with a slirp4netns that supports both options runs");
        let text = std::fs::read_to_string(&report).unwrap_or_else(|e| {
            panic!(
                "the reach probe wrote no report ({e}): {:?}",
                fake.invocations()
            )
        });
        let arrivals: BTreeMap<&'static str, (usize, usize)> = destinations
            .iter()
            .map(|d| (d.name, d.arrivals(Duration::from_millis(500))))
            .collect();
        (text, arrivals)
    })
    .expect("the test network")
}

/// From inside the confinement a launch gives slirp4netns (a fake that execs
/// this binary's reach probe, standing for a slirp4netns a libslirp bug
/// turned against its host), TCP, UDP and connected UDP to the host's
/// loopback, to the cloud metadata service (`169.254.169.254`) and to
/// another host of its LAN, in private space and in public space (an
/// on-link neighbour no private range holds), all fail with `EACCES`, and
/// nothing arrives there; to `fd00:ec2::254` and to an IPv6 global-unicast
/// neighbour they fail with `EAFNOSUPPORT`, since the socket filter lets
/// slirp4netns make no IPv6 socket at all; to a public address all three
/// work and arrive (the control) (SEC-464).
#[test]
fn slirp4netns_cannot_reach_the_hosts_loopback_metadata_or_lan() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if let Some(reason) = test_network_skip_reason() {
        skip_void!(reason);
    }
    let (text, arrivals) = probe_test_network("inet-reach", vec![]);
    let found: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
    let refused = format!("errno {}", nix::libc::EACCES);
    // An IPv6 destination never reaches the broker: slirp4netns runs without
    // `--enable-ipv6`, and its socket filter refuses every `AF_INET6` socket.
    let no_ipv6_socket = format!("errno {}", nix::libc::EAFNOSUPPORT);
    let mut blocked = vec![
        ("loopback", &refused),
        ("metadata", &refused),
        ("lan", &refused),
        ("onlink", &refused),
    ];
    if test_network::ipv6_available() {
        blocked.push(("metadata6", &no_ipv6_socket));
        blocked.push(("onlink6", &no_ipv6_socket));
    } else {
        // Named, not silent: the skip record lists this half as not run.
        ci_skip_tracker::record_skipped_test(
            &format!("{}::fd00:ec2::254", ci_skip_tracker::current_test_name()),
            "this kernel has no IPv6 (ipv6.disable=1), so nothing here can reach an IPv6 \
             address; the policy's unit tests cover fd00:ec2::254",
        );
    }
    for (name, refusal) in blocked {
        for kind in ["tcp", "udp", "udpc"] {
            assert_eq!(
                found.get(format!("inet_{name}_{kind}").as_str()),
                Some(&refusal.as_str()),
                "{kind} to the {name} destination must be refused: {text}"
            );
        }
        assert_eq!(
            arrivals.get(name),
            Some(&(0, 0)),
            "nothing may arrive at the {name} destination: {arrivals:?}\n{text}"
        );
    }
    for kind in ["tcp", "udp", "udpc"] {
        assert_eq!(
            found.get(format!("inet_public_{kind}").as_str()),
            Some(&"reached"),
            "{kind} to the public destination still works: {text}"
        );
    }
    assert_eq!(
        arrivals.get("public"),
        Some(&(1, 2)),
        "the public destination gets the connection and both datagrams: {arrivals:?}\n{text}"
    );
}

/// An admission opens the host's LAN to slirp4netns, never the cloud
/// metadata service: a launch that admits `169.254.169.254` and an on-link
/// neighbour to slirp4netns's host side, as an IP literal in an allowlist
/// would, leaves the metadata service refused with `EACCES` (TCP, UDP and
/// connected UDP), and nothing arrives there, while the admitted neighbour
/// and the public address are reached (SEC-464).
#[test]
fn slirp4netns_admissions_never_open_the_metadata_service() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if let Some(reason) = test_network_skip_reason() {
        skip_void!(reason);
    }
    let admissions = vec![
        EgressNetwork::from(IpAddr::V4(test_network::METADATA_V4)),
        EgressNetwork::from(IpAddr::V4(test_network::ONLINK_PEER_V4)),
    ];
    let (text, arrivals) = probe_test_network("inet-admitted", admissions);
    let found: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
    let refused = format!("errno {}", nix::libc::EACCES);
    for kind in ["tcp", "udp", "udpc"] {
        assert_eq!(
            found.get(format!("inet_metadata_{kind}").as_str()),
            Some(&refused.as_str()),
            "{kind} to the admitted metadata service must still be refused: {text}"
        );
    }
    assert_eq!(
        arrivals.get("metadata"),
        Some(&(0, 0)),
        "nothing may arrive at the metadata service: {arrivals:?}\n{text}"
    );
    for name in ["onlink", "public"] {
        for kind in ["tcp", "udp", "udpc"] {
            assert_eq!(
                found.get(format!("inet_{name}_{kind}").as_str()),
                Some(&"reached"),
                "{kind} to the {name} destination works: {text}"
            );
        }
        assert_eq!(
            arrivals.get(name),
            Some(&(1, 2)),
            "the {name} destination gets the connection and both datagrams: \
             {arrivals:?}\n{text}"
        );
    }
}

/// The private destinations a user lists in their Agent Harbor configuration
/// directory (`sandbox-private-destinations.toml`, SEC-464's interim
/// allowlist) are what a launch's slirp4netns may reach on the host's LAN,
/// and nothing more: the LAN host the file names whole gets the connection
/// and both datagrams, the on-link neighbour it names at another port only
/// and the metadata service stay refused with `EACCES`, and nothing arrives
/// there.
#[test]
fn slirp4netns_reaches_the_private_destinations_the_user_lists() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let user_env = scratch_user_env::ScratchUserEnv::new();
    if let Some(reason) = test_network_skip_reason() {
        skip_void!(reason);
    }
    let config = user_env.home().join(".config").join("agent-harbor");
    std::fs::create_dir_all(&config).expect("the scratch configuration directory");
    let file = config.join(sandbox_core::PRIVATE_DESTINATIONS_FILE_NAME);
    // The probe's listeners take ephemeral ports, never port 1.
    std::fs::write(
        &file,
        format!(
            "destinations = [\"{}\", \"{}:1\"]\n",
            test_network::LAN_PEER_V4,
            test_network::ONLINK_PEER_V4
        ),
    )
    .expect("the user's private destinations");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let (text, arrivals) = probe_test_network("inet-user-listed", vec![]);
    let found: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
    let refused = format!("errno {}", nix::libc::EACCES);
    for name in ["onlink", "metadata", "loopback"] {
        for kind in ["tcp", "udp", "udpc"] {
            assert_eq!(
                found.get(format!("inet_{name}_{kind}").as_str()),
                Some(&refused.as_str()),
                "{kind} to the {name} destination must still be refused: {text}"
            );
        }
        assert_eq!(
            arrivals.get(name),
            Some(&(0, 0)),
            "nothing may arrive at the {name} destination: {arrivals:?}\n{text}"
        );
    }
    for name in ["lan", "public"] {
        for kind in ["tcp", "udp", "udpc"] {
            assert_eq!(
                found.get(format!("inet_{name}_{kind}").as_str()),
                Some(&"reached"),
                "{kind} to the {name} destination works: {text}"
            );
        }
        assert_eq!(
            arrivals.get(name),
            Some(&(1, 2)),
            "the {name} destination gets the connection and both datagrams: \
             {arrivals:?}\n{text}"
        );
    }
}

/// The variable through which the real-launch test asks this binary, as the
/// sandbox's workload, to connect to the host (see [`guest_client`]).
const GUEST_CONNECT: &str = "AH_SLIRP_GUEST_CONNECT";

/// What the sandbox's workload in [`slirp4netns_real_launch_runs_confined`]
/// runs (this binary, as that test with [`GUEST_CONNECT`] set) to send
/// `guest` over TCP to `target` on the host, through slirp4netns.
fn guest_client(target: &str) {
    let address: std::net::SocketAddr = target.parse().expect(GUEST_CONNECT);
    let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(10))
        .expect("connect to the host through slirp4netns");
    stream.write_all(b"guest\n").expect("send to the host");
}

/// What `/proc/<pid>/status` and `/proc/<pid>/mountinfo` say about a process.
#[derive(Debug, Clone, Default)]
struct Confinement {
    /// The `Seccomp:` mode (2 = filter).
    seccomp: Option<u32>,
    /// `Seccomp_filters:`, the number of stacked filters (Linux 5.10+).
    seccomp_filters: Option<u32>,
    /// `Uid:`: its real, effective, saved and filesystem uids.
    uids: Vec<u32>,
    /// `Gid:`: its real, effective, saved and filesystem gids.
    gids: Vec<u32>,
    /// `Groups:`: its supplementary groups.
    groups: String,
    /// `CapAmb:`: its ambient capabilities.
    cap_amb: String,
    /// `/proc/<pid>/cmdline`: its arguments, `argv[0]` first.
    args: Vec<String>,
    /// `/proc/<pid>/mountinfo`, to compare with this process's own.
    mountinfo: String,
}

/// The live `slirp4netns` children of this process and their confinement.
/// A zombie (stopped, not yet reaped) is left out: it has no namespaces left
/// to read, so its `mountinfo` is empty while its `status` still reads.
fn slirp4netns_children() -> Vec<(u32, Confinement)> {
    slirp4netns_children_of(std::process::id())
}

/// The live `slirp4netns` children of the process `parent`, as
/// [`slirp4netns_children`] reads them.
fn slirp4netns_children_of(me: u32) -> Vec<(u32, Confinement)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
            let field = |name: &str| {
                status.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim().to_string())
            };
            if field("Name:")? != "slirp4netns" || field("PPid:")?.parse::<u32>().ok()? != me {
                return None;
            }
            if field("State:")?.starts_with('Z') {
                return None;
            }
            let mountinfo = std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).ok()?;
            if mountinfo.is_empty() {
                // It exited between the two reads.
                return None;
            }
            let ids = |name: &str| {
                field(name)
                    .map(|v| v.split_whitespace().filter_map(|id| id.parse().ok()).collect())
                    .unwrap_or_default()
            };
            Some((
                pid,
                Confinement {
                    seccomp: field("Seccomp:").and_then(|v| v.parse().ok()),
                    seccomp_filters: field("Seccomp_filters:").and_then(|v| v.parse().ok()),
                    uids: ids("Uid:"),
                    gids: ids("Gid:"),
                    groups: field("Groups:").unwrap_or_default(),
                    cap_amb: field("CapAmb:").unwrap_or_default(),
                    args: std::fs::read(format!("/proc/{pid}/cmdline"))
                        .map(|raw| {
                            raw.split(|byte| *byte == 0)
                                .filter(|arg| !arg.is_empty())
                                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                                .collect()
                        })
                        .unwrap_or_default(),
                    mountinfo,
                },
            ))
        })
        .collect()
}

/// With the real slirp4netns: the sandbox gets its `tap0` uplink (the
/// launch works), the running slirp4netns has two stacked seccomp filters
/// (the launch's socket filter and its own) and a mount namespace of its
/// own, holding `/etc`. The workload's TCP connection to a public address,
/// which slirp4netns opens for it through the host-reach broker, arrives (the
/// control of audit #464); its connection to another host of the LAN fails,
/// and nothing arrives there. A root launch's slirp4netns runs as nobody, is
/// never seen with a root uid, and keeps no supplementary group and no
/// ambient capability; a user's runs as the user (audit #561).
#[test]
fn slirp4netns_real_launch_runs_confined() {
    // Run by this test's own workload as the guest client ([`guest_client`]):
    // inside the sandbox, it launches nothing.
    if let Ok(target) = std::env::var(GUEST_CONNECT) {
        guest_client(&target);
        return;
    }
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    let Some(slirp4netns) = on_path("slirp4netns") else {
        skip_void!("slirp4netns not on PATH: the real confinement cannot be observed");
    };
    let help = std::process::Command::new(&slirp4netns)
        .arg("--help")
        .reliable_output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    if !(help.contains("--enable-sandbox") && help.contains("--enable-seccomp")) {
        skip_void!("the installed slirp4netns predates --enable-sandbox/--enable-seccomp");
    }
    if std::fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun").is_err() {
        skip_void!("/dev/net/tun cannot be opened: slirp4netns cannot create tap0");
    }
    if !test_network::can_make_network_namespaces() {
        skip_void!("this process cannot make the test network's namespaces (run as root)");
    }
    let exe = std::env::current_exe().expect("this test binary");
    let (outcome, (sighting, as_root), received, lan_arrivals) = in_test_network(|destinations| {
        let find = |name: &str| {
            destinations
                .iter()
                .find(|d| d.name == name)
                .expect("a test network destination")
        };
        let (public, lan) = (find("public"), find("lan"));
        // Watch this process's slirp4netns children while the launch runs;
        // the last sighting is taken while the command holds the sandbox
        // open, after slirp4netns reported its network ready.
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let receiver = scope.spawn(|| {
                let deadline = std::time::Instant::now() + Duration::from_secs(60);
                while std::time::Instant::now() < deadline {
                    match public.tcp.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                            let mut text = String::new();
                            let _ = stream.read_to_string(&mut text);
                            return Some(text);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => return None,
                    }
                }
                None
            });
            let watcher = scope.spawn(|| {
                let mut last = None;
                // Every sighting of the slirp4netns that serves the sandbox
                // (the one given `--ready-fd`) with a root uid (#561). The
                // launch's `--help` and `--version` probes before it run as
                // the launcher: they read their arguments only, no packet.
                let mut as_root = Vec::new();
                let serving = |seen: &Confinement| seen.args.iter().any(|a| a == "--ready-fd");
                while !done.load(Ordering::SeqCst) {
                    let children = slirp4netns_children();
                    as_root.extend(
                        children
                            .iter()
                            .filter(|(_, seen)| serving(seen) && seen.uids.contains(&0))
                            .map(|(pid, seen)| (*pid, seen.uids.clone())),
                    );
                    if let Some(seen) = children.into_iter().find(|(_, seen)| serving(seen)) {
                        last = Some(seen);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                (last, as_root)
            });
            let client = |target: SocketAddr| {
                format!(
                    "{GUEST_CONNECT}='{target}' '{}' --exact \
                     slirp4netns_real_launch_runs_confined --nocapture --test-threads=1 \
                     >/dev/null 2>&1",
                    exe.display()
                )
            };
            let workload = format!(
                "for i in $(seq 1 50); do \
                   if ip -4 addr show tap0 2>/dev/null | grep -q 'inet 10.0.2.100/'; then \
                     {} || exit 8; {} && exit 9; sleep 2; exit 0; fi; sleep 0.1; done; exit 7",
                client(public.address()),
                client(lan.address()),
            );
            let outcome = launch_with_internet(&["sh", "-c", &workload]);
            done.store(true, Ordering::SeqCst);
            (
                outcome,
                watcher.join().expect("watcher"),
                receiver.join().expect("receiver"),
                lan.arrivals(Duration::from_millis(500)),
            )
        })
    })
    .expect("the test network");
    outcome.expect(
        "the sandbox gets its tap0 uplink (10.0.2.100) from slirp4netns, and its workload \
         connects to the public address through it (exit 8: that connection failed; exit 9: \
         its connection to the LAN went through)",
    );
    assert_eq!(
        received.as_deref(),
        Some("guest\n"),
        "the workload's connection to the public address arrives through slirp4netns"
    );
    assert_eq!(
        lan_arrivals,
        (0, 0),
        "nothing of the workload's reaches the LAN through slirp4netns"
    );
    let (pid, confinement) = sighting.expect("slirp4netns ran as a child of the launcher");
    assert_eq!(
        confinement.seccomp,
        Some(2),
        "slirp4netns (pid {pid}) must run under a seccomp filter: {confinement:?}"
    );
    if let Some(filters) = confinement.seccomp_filters {
        assert!(
            filters >= 2,
            "slirp4netns (pid {pid}) must run under the launch's socket filter and its own \
             --enable-seccomp filter: {confinement:?}"
        );
    }
    let own = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    assert!(
        confinement.mountinfo != own
            && confinement
                .mountinfo
                .lines()
                .any(|l| l.split_whitespace().nth(4) == Some("/etc")),
        "slirp4netns (pid {pid}) must run in a mount namespace of its own holding /etc: \
         {confinement:?}"
    );
    // #561: never root. A root launch's runs as nobody (65534), a user's as
    // the user (the control); both drop their ambient capabilities by the
    // time they are confined.
    let (uid, gid) = (
        nix::unistd::geteuid().as_raw(),
        nix::unistd::getegid().as_raw(),
    );
    let (want_uid, want_gid) = if uid == 0 { (65534, 65534) } else { (uid, gid) };
    assert_eq!(
        (confinement.uids.as_slice(), confinement.gids.as_slice()),
        (&[want_uid; 4][..], &[want_gid; 4][..]),
        "slirp4netns (pid {pid}) of a launch by uid {uid} must run as uid and gid \
         {want_uid}:{want_gid}, never root: {confinement:?}"
    );
    assert!(
        as_root.is_empty(),
        "slirp4netns was seen with a root uid (pid, uids): {as_root:?}"
    );
    if uid == 0 {
        assert_eq!(
            confinement.groups, "",
            "slirp4netns (pid {pid}) keeps none of root's groups: {confinement:?}"
        );
    }
    assert_eq!(
        confinement.cap_amb, "0000000000000000",
        "slirp4netns (pid {pid}) keeps no ambient capability once confined: {confinement:?}"
    );
}

/// The variable that makes this binary the launcher
/// [`slirp4netns_dies_with_its_killed_launcher`] kills.
const OWNER_DEATH_LAUNCHER: &str = "AH_SLIRP_OWNER_DEATH_LAUNCHER";

/// The launcher that [`slirp4netns_dies_with_its_killed_launcher`] kills
/// (this binary, as that test with [`OWNER_DEATH_LAUNCHER`] set): a launch
/// with internet access that dies with it, whose command sleeps. It launches
/// in the scratch user environment of the test that spawned it, inherited,
/// and makes none of its own: killed, it could not remove one.
fn owner_death_launcher() -> ! {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    assert!(
        home.as_deref()
            .is_some_and(|home| home.starts_with(scratch_user_env::fixture_base())),
        "the killed launcher runs in the scratch home of the test that spawned it, \
         not in {home:?}"
    );
    let outcome = internet_launch(&["sleep", "60"]).dying_with_parent().exec_as_pid1();
    panic!("the launch was to be killed, and ended: {outcome:?}");
}

/// The real slirp4netns of a launch dies with its launcher when the launcher
/// is killed (`PR_SET_PDEATHSIG`). A root launch runs it as nobody and it
/// enters a user namespace nobody owns, which keeps that signal: entering
/// one another uid owns clears it (`commit_creds`), and would leave it
/// running once its launcher is gone (audit #561).
#[test]
fn slirp4netns_dies_with_its_killed_launcher() {
    // Run by this test as the launcher it kills ([`owner_death_launcher`]).
    if std::env::var_os(OWNER_DEATH_LAUNCHER).is_some() {
        owner_death_launcher();
    }
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if !ip_available() {
        skip_void!("ip (iproute2) not on PATH: a network namespace launch needs it");
    }
    let Some(slirp4netns) = on_path("slirp4netns") else {
        skip_void!("slirp4netns not on PATH: its life cannot be observed");
    };
    let help = std::process::Command::new(&slirp4netns)
        .arg("--help")
        .reliable_output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    if !(help.contains("--enable-sandbox") && help.contains("--enable-seccomp")) {
        skip_void!("the installed slirp4netns predates --enable-sandbox/--enable-seccomp");
    }
    if std::fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun").is_err() {
        skip_void!("/dev/net/tun cannot be opened: slirp4netns cannot create tap0");
    }
    let exe = std::env::current_exe().expect("this test binary");
    let mut launcher = std::process::Command::new(&exe)
        .args([
            "--exact",
            "slirp4netns_dies_with_its_killed_launcher",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(OWNER_DEATH_LAUNCHER, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the launcher");
    // Its slirp4netns, once confined: past entering its anchor's user
    // namespace, which comes before its own mount namespace.
    let own = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let slirp = loop {
        let confined = slirp4netns_children_of(launcher.id())
            .into_iter()
            .find(|(_, seen)| seen.mountinfo != own)
            .map(|(pid, _)| pid);
        if confined.is_some()
            || std::time::Instant::now() > deadline
            || launcher.try_wait().ok().flatten().is_some()
        {
            break confined;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = launcher.kill();
    let _ = launcher.wait();
    let Some(slirp) = slirp else {
        panic!("the launch never ran a confined slirp4netns");
    };
    // Gone, or a zombie its new parent has not reaped yet.
    let alive = |pid: u32| {
        std::fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("State:"))
                .is_some_and(|state| !state.trim_start().starts_with('Z'))
        })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while alive(slirp) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let survived = alive(slirp);
    if survived {
        // SAFETY: a plain signal to the stray process found above.
        unsafe { nix::libc::kill(slirp as nix::libc::pid_t, nix::libc::SIGKILL) };
    }
    assert!(
        !survived,
        "slirp4netns (pid {slirp}) outlived its killed launcher by 10 s: it lost its \
         parent-death signal"
    );
}
