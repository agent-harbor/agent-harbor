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
//! - with the real slirp4netns, the running process has its own mount
//!   namespace and a seccomp filter while the sandbox has its `tap0` uplink.
//!
//! The first five use a fake `slirp4netns`, a shell script that records how
//! it was run and reports ready on `--ready-fd` when given one. A launch runs
//! only helpers it reaches through root-controlled entries, so these skip
//! unless the fixtures are root's (run as root). The last needs the real
//! slirp4netns (with both options) and `/dev/net/tun`, and skips without
//! them. All need `ip` (the sandbox's loopback) and user namespaces.
//!
//! `PATH` and the working directory are process-wide, so every test holds
//! [`ENV_LOCK`] while it changes them and launches.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::ffi::{OsStr, OsString};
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

/// A fake `slirp4netns` in a directory of its own. It appends `probe` to
/// `invocations.log` beside it when run with `--help`, and prints the help
/// text; any other run appends `run <arguments>`, writes `1` to the
/// descriptor `--ready-fd` names (when it names one), and sleeps until the
/// launch stops it, like a slirp4netns serving the sandbox.
struct FakeSlirp4netns {
    dir: PathBuf,
}

impl FakeSlirp4netns {
    fn new(dir: &Path, help: &str) -> Self {
        std::fs::create_dir_all(dir).expect("fake slirp4netns dir");
        std::fs::write(dir.join("help.txt"), help).expect("fake help text");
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
echo "run $*" >> "$here/invocations.log"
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

/// What `/proc/<pid>/status` and `/proc/<pid>/mountinfo` say about a process.
#[derive(Debug, Clone, Default)]
struct Confinement {
    /// The `Seccomp:` mode (2 = filter).
    seccomp: Option<u32>,
    /// `/proc/<pid>/mountinfo`, to compare with this process's own.
    mountinfo: String,
}

/// The `slirp4netns` children of this process and their confinement.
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
            let mountinfo =
                std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).unwrap_or_default();
            Some((
                pid,
                Confinement {
                    seccomp: field("Seccomp:").and_then(|v| v.parse().ok()),
                    mountinfo,
                },
            ))
        })
        .collect()
}

/// With the real slirp4netns: the sandbox gets its `tap0` uplink (the
/// launch works), and the running slirp4netns has a seccomp filter and a
/// mount namespace of its own, holding `/etc`.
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

    // Watch this process's slirp4netns children while the launch runs; the
    // last sighting is taken while the command holds the sandbox open, after
    // slirp4netns reported its network ready.
    let done = AtomicBool::new(false);
    let (outcome, sighting) = std::thread::scope(|scope| {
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
        let outcome = launch_with_internet(&[
            "sh",
            "-c",
            "for i in $(seq 1 50); do \
               if ip -4 addr show tap0 2>/dev/null | grep -q 'inet 10.0.2.100/'; then \
                 sleep 2; exit 0; fi; sleep 0.1; done; exit 7",
        ]);
        done.store(true, Ordering::SeqCst);
        (outcome, watcher.join().expect("watcher"))
    });
    outcome.expect("the sandbox gets its tap0 uplink (10.0.2.100) from slirp4netns");
    let (pid, confinement) = sighting.expect("slirp4netns ran as a child of the launcher");
    assert_eq!(
        confinement.seccomp,
        Some(2),
        "slirp4netns (pid {pid}) must run under a seccomp filter: {confinement:?}"
    );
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
