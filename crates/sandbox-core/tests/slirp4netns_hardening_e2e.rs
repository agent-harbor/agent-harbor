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
//! - with the real slirp4netns, the running process has its own mount
//!   namespace and two stacked seccomp filters (the launch's and its own),
//!   the sandbox has its `tap0` uplink, and the workload's TCP connection to
//!   the host reaches it through slirp4netns (the control of #464).
//!
//! All but the last use a fake `slirp4netns`, a shell script that records how
//! it was run and reports ready on `--ready-fd` when given one. A launch runs
//! only helpers it reaches through root-controlled entries, so these skip
//! unless the fixtures are root's (run as root). The last needs the real
//! slirp4netns (with both options), `/dev/net/tun` and an address of the host
//! other than loopback, and skips without them. All need `ip` (the sandbox's
//! loopback) and user namespaces.
//!
//! `PATH` and the working directory are process-wide, so every test holds
//! [`ENV_LOCK`] while it changes them and launches.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use ci_skip_tracker::skip_void;
use sandbox_core::NamespaceConfig;
use sandbox_core::process::{ProcessConfig, ProcessManager};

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
/// one), and sleeps until the launch stops it, like a slirp4netns serving the
/// sandbox.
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
    if [ "$prev" = "--ready-fd" ]; then eval "printf 1 >&$arg"; fi
    prev=$arg
done
exec sleep 60
"#
            .replace("@HERE@", here),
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

    /// Run [`slirp4netns_reach_probe`] (this test binary) as slirp4netns,
    /// before it reports ready, against the given host sockets; it writes its
    /// report to `report`.
    fn with_reach_probe(self, report: &Path, unix_path: &Path, abstract_name: &str) -> Self {
        let exe = std::env::current_exe().expect("this test binary");
        ah_test_process_tree::write_executable(
            self.dir.join("probe"),
            format!(
                "#!/bin/sh\nexec env {REACH_PROBE_REPORT}='{}' {REACH_PROBE_UNIX}='{}' \
                 {REACH_PROBE_ABSTRACT}='{abstract_name}' '{}' --exact slirp4netns_reach_probe \
                 --nocapture --test-threads=1 >/dev/null 2>&1\n",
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
/// base (not `/tmp`, which the sandbox replaces with its own).
fn fixture(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("slirp-{label}-"))
        .tempdir_in(scratch_user_env::fixture_base())
        .expect("fixture dir")
}

/// Launch `command` in a sandbox with its own user, mount, PID and network
/// namespaces that asks for internet access, with the workload's `PATH` set
/// to the launcher's.
fn launch_with_internet(command: &[&str]) -> Result<(), String> {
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
    ProcessManager::with_config(config)
        .with_namespace_config(namespaces)
        .exec_as_pid1()
        .map_err(|e| e.to_string())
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
/// what it can reach (see [`slirp4netns_reach_probe`]).
const REACH_PROBE_REPORT: &str = "AH_SLIRP_REACH_PROBE_REPORT";
const REACH_PROBE_UNIX: &str = "AH_SLIRP_REACH_PROBE_UNIX";
const REACH_PROBE_ABSTRACT: &str = "AH_SLIRP_REACH_PROBE_ABSTRACT";

/// How an attempt ended, as the probe reports it.
fn attempt<T>(result: std::io::Result<T>) -> String {
    match result {
        Ok(_) => "reached".to_string(),
        Err(e) => format!("errno {}", e.raw_os_error().unwrap_or(-1)),
    }
}

/// Not a check of its own: what a fake slirp4netns runs (this binary, with
/// `--exact slirp4netns_reach_probe`) to report, from inside the confinement
/// a launch gives slirp4netns, which host sockets it can reach. Without its
/// variables it does nothing.
#[test]
fn slirp4netns_reach_probe() {
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
    let Some(report) = std::env::var_os(REACH_PROBE_REPORT) else {
        return;
    };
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
    let lines = [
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

/// The variable through which the real-launch test asks this binary, as the
/// sandbox's workload, to connect to the host (see
/// [`slirp4netns_guest_client`]).
const GUEST_CONNECT: &str = "AH_SLIRP_GUEST_CONNECT";

/// Not a check of its own: the sandbox's workload in
/// [`slirp4netns_real_launch_runs_confined`] runs this binary with
/// `--exact slirp4netns_guest_client` to send `guest` over TCP to the host,
/// through slirp4netns. Without its variable it does nothing.
#[test]
fn slirp4netns_guest_client() {
    let Ok(target) = std::env::var(GUEST_CONNECT) else {
        return;
    };
    let address: std::net::SocketAddr = target.parse().expect(GUEST_CONNECT);
    let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(10))
        .expect("connect to the host through slirp4netns");
    stream.write_all(b"guest\n").expect("send to the host");
}

/// An address of this host other than loopback, which the sandbox reaches
/// through slirp4netns (`--disable-host-loopback` refuses only loopback): the
/// source address of the default route, if there is one.
fn host_address() -> Option<std::net::IpAddr> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("198.51.100.1:9").ok()?;
    let address = probe.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

/// What `/proc/<pid>/status` and `/proc/<pid>/mountinfo` say about a process.
#[derive(Debug, Clone, Default)]
struct Confinement {
    /// The `Seccomp:` mode (2 = filter).
    seccomp: Option<u32>,
    /// `Seccomp_filters:`, the number of stacked filters (Linux 5.10+).
    seccomp_filters: Option<u32>,
    /// `/proc/<pid>/mountinfo`, to compare with this process's own.
    mountinfo: String,
}

/// The live `slirp4netns` children of this process and their confinement.
/// A zombie (stopped, not yet reaped) is left out: it has no namespaces left
/// to read, so its `mountinfo` is empty while its `status` still reads.
fn slirp4netns_children() -> Vec<(u32, Confinement)> {
    let me = std::process::id();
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
            Some((
                pid,
                Confinement {
                    seccomp: field("Seccomp:").and_then(|v| v.parse().ok()),
                    seccomp_filters: field("Seccomp_filters:").and_then(|v| v.parse().ok()),
                    mountinfo,
                },
            ))
        })
        .collect()
}

/// With the real slirp4netns: the sandbox gets its `tap0` uplink (the
/// launch works), the running slirp4netns has two stacked seccomp filters
/// (the launch's socket filter and its own) and a mount namespace of its
/// own, holding `/etc`, and the workload's TCP connection to the host, which
/// slirp4netns opens for it under the socket filter, arrives (the control of
/// audit #464).
#[test]
fn slirp4netns_real_launch_runs_confined() {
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
    let Some(host) = host_address() else {
        skip_void!("this host has no address other than loopback for the sandbox to reach");
    };
    let listener = std::net::TcpListener::bind((host, 0)).expect("host listener");
    let target = listener.local_addr().expect("listener address");
    listener.set_nonblocking(true).expect("non-blocking listener");
    let exe = std::env::current_exe().expect("this test binary");

    // Watch this process's slirp4netns children while the launch runs; the
    // last sighting is taken while the command holds the sandbox open, after
    // slirp4netns reported its network ready.
    let done = AtomicBool::new(false);
    let (outcome, sighting, received) = std::thread::scope(|scope| {
        let receiver = scope.spawn(|| {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while std::time::Instant::now() < deadline {
                match listener.accept() {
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
            while !done.load(Ordering::SeqCst) {
                if let Some(seen) = slirp4netns_children().into_iter().next() {
                    last = Some(seen);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            last
        });
        let workload = format!(
            "for i in $(seq 1 50); do \
               if ip -4 addr show tap0 2>/dev/null | grep -q 'inet 10.0.2.100/'; then \
                 {GUEST_CONNECT}='{target}' '{}' --exact slirp4netns_guest_client \
                   --nocapture --test-threads=1 >/dev/null 2>&1 || exit 8; \
                 sleep 2; exit 0; fi; sleep 0.1; done; exit 7",
            exe.display()
        );
        let outcome = launch_with_internet(&["sh", "-c", &workload]);
        done.store(true, Ordering::SeqCst);
        (
            outcome,
            watcher.join().expect("watcher"),
            receiver.join().expect("receiver"),
        )
    });
    outcome.expect(
        "the sandbox gets its tap0 uplink (10.0.2.100) from slirp4netns, and its workload \
         connects to the host through it (exit 8: the connection failed)",
    );
    assert_eq!(
        received.as_deref(),
        Some("guest\n"),
        "the workload's connection to {target} arrives through slirp4netns"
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
}
