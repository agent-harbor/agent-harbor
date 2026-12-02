// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux [`ContractHost`] and the isolation the suite runs in on Linux.
//!
//! # Isolation
//!
//! The suite kills process trees and walks `/proc`; it must never do that
//! among the host's processes. [`isolated`] re-executes the calling test
//! binary, running only the named test, inside:
//!
//! 1. a transient systemd user scope with `Delegate=yes`
//!    (<https://systemd.io/CGROUP_DELEGATION/>), so the test owns a cgroup
//!    subtree: it moves itself into `<scope>/supervisor` and enables the
//!    memory controller for the scope's children, which makes the scope the
//!    delegated parent session cgroups are created under; and, when asked,
//! 2. a new user and PID namespace (`unshare -Urfp --mount-proc`), so every
//!    process the test can see is its own, and `ns_last_pid` can be written
//!    to force a PID to be reused. Its PID 1 is a reaper stage of the same
//!    binary that reaps every orphan, as `init` or a subreaper does on a real
//!    host, and runs the test body as its child.
//!
//! When the environment cannot provide this, the test fails with the remedy;
//! it never runs the body unisolated and never passes without it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::ContractHost;
use crate::linux::own_cgroup_dir;

/// The stage of [`isolated`] the current process is in.
pub const STAGE_ENV: &str = "AH_CONTRACT_ISOLATION_STAGE";
/// The delegated cgroup the body may create session cgroups under.
pub const DELEGATED_ROOT_ENV: &str = "AH_CONTRACT_DELEGATED_ROOT";
/// A file the scope stage creates once it holds a delegated cgroup.
const MARKER_ENV: &str = "AH_CONTRACT_ISOLATION_MARKER";

/// What [`isolated`] provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// A delegated systemd user scope; the host's PID namespace.
    DelegatedScope,
    /// A delegated scope and a new user and PID namespace.
    DelegatedScopeAndPidNamespace,
}

/// The isolated environment the test body runs in.
#[derive(Debug, Clone)]
pub struct IsolatedEnv {
    /// A cgroup with no processes of its own and the memory controller
    /// enabled for its children, delegated to this user.
    pub delegated_root: PathBuf,
}

fn find_program(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

fn reexec(test_name: &str) -> Command {
    let exe = std::env::current_exe()
        .unwrap_or_else(|error| panic!("isolation: cannot find the running test binary: {error}"));
    let mut command = Command::new(exe);
    command.args(["--exact", test_name, "--nocapture", "--test-threads=1"]);
    command
}

/// Run `test_name` (the calling test's exact libtest name) isolated.
///
/// Returns the environment when the current process is the isolated body,
/// and `None` in every enclosing stage, after the body has passed: the
/// caller returns at once on `None`. An enclosing stage panics when the
/// isolation cannot be established or the body failed.
#[must_use]
pub fn isolated(test_name: &str, isolation: Isolation) -> Option<IsolatedEnv> {
    match std::env::var(STAGE_ENV).as_deref() {
        Err(_) => {
            outer_stage(test_name);
            None
        }
        Ok("scope") => scope_stage(test_name, isolation),
        Ok("init") => {
            init_stage(test_name);
            None
        }
        Ok("body") => Some(IsolatedEnv {
            delegated_root: std::env::var_os(DELEGATED_ROOT_ENV)
                .map(PathBuf::from)
                .unwrap_or_else(|| panic!("isolation: {DELEGATED_ROOT_ENV} is not set")),
        }),
        Ok(other) => panic!("isolation: unknown stage {other:?}"),
    }
}

fn outer_stage(test_name: &str) {
    let Some(systemd_run) = find_program("systemd-run") else {
        panic!(
            "isolation: `systemd-run` is not on PATH. This test needs a delegated cgroup: \
             run it on a host with a systemd user manager (`systemctl --user status`)."
        );
    };
    let marker_dir = tempfile::tempdir()
        .unwrap_or_else(|error| panic!("isolation: cannot create a marker directory: {error}"));
    let marker = marker_dir.path().join("entered-scope");
    let mut command = Command::new(systemd_run);
    command.args([
        "--user",
        "--scope",
        "--quiet",
        "-p",
        "Delegate=yes",
        "-p",
        "MemoryMax=4G",
        "-p",
        "MemorySwapMax=0",
        "-p",
        "TasksMax=2048",
        "--",
    ]);
    let inner = reexec(test_name);
    command.arg(inner.get_program()).args(inner.get_args());
    command.env(STAGE_ENV, "scope").env(MARKER_ENV, &marker);
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("isolation: cannot run systemd-run: {error}"));
    if !marker.exists() {
        panic!(
            "isolation: could not enter a delegated systemd user scope (systemd-run exited \
             {status}). Remedy: run under a user session with a running `systemd --user` \
             (and `loginctl enable-linger` for a non-login shell) on a cgroup v2 host."
        );
    }
    assert!(
        status.success(),
        "isolation: the isolated test failed ({status})"
    );
}

fn scope_stage(test_name: &str, isolation: Isolation) -> Option<IsolatedEnv> {
    let scope = own_cgroup_dir()
        .unwrap_or_else(|| panic!("isolation: this process is in no cgroup v2 directory"));
    let supervisor = scope.join("supervisor");
    let delegated = fs::create_dir(&supervisor)
        .and_then(|()| fs::write(supervisor.join("cgroup.procs"), "0"))
        .and_then(|()| fs::write(scope.join("cgroup.subtree_control"), "+memory"));
    if let Err(error) = delegated {
        panic!(
            "isolation: the scope {} is not delegated to this user ({error}). Remedy: a \
             systemd version that honours `Delegate=yes` for user scopes, with the memory \
             controller available to the user manager (`cat \
             /sys/fs/cgroup/user.slice/user-$UID.slice/cgroup.subtree_control`).",
            scope.display()
        );
    }
    if let Some(marker) = std::env::var_os(MARKER_ENV) {
        fs::write(marker, b"").unwrap_or_else(|error| panic!("isolation: marker: {error}"));
    }
    match isolation {
        Isolation::DelegatedScope => Some(IsolatedEnv {
            delegated_root: scope,
        }),
        Isolation::DelegatedScopeAndPidNamespace => {
            let Some(unshare) = find_program("unshare") else {
                panic!("isolation: `unshare` (util-linux) is not on PATH");
            };
            let inner = reexec(test_name);
            let status = Command::new(unshare)
                .args([
                    "--user",
                    "--map-root-user",
                    "--fork",
                    "--pid",
                    "--mount-proc",
                    "--kill-child",
                ])
                .arg(inner.get_program())
                .args(inner.get_args())
                .env(STAGE_ENV, "init")
                .env(DELEGATED_ROOT_ENV, &scope)
                .status()
                .unwrap_or_else(|error| panic!("isolation: cannot run unshare: {error}"));
            assert!(
                status.success(),
                "isolation: the body in the PID namespace failed ({status}); if unshare itself \
                 failed, unprivileged user namespaces are disabled on this host \
                 (kernel.unprivileged_userns_clone / user.max_user_namespaces)"
            );
            None
        }
    }
}

/// PID 1 of the namespace: run the body as a child and reap every orphan
/// until it exits. When this returns the namespace ends and the kernel kills
/// whatever is left in it.
fn init_stage(test_name: &str) {
    // SAFETY: getpid(2).
    assert_eq!(
        unsafe { libc::getpid() },
        1,
        "isolation: the init stage is not PID 1"
    );
    let body = reexec(test_name)
        .env(STAGE_ENV, "body")
        .spawn()
        .unwrap_or_else(|error| panic!("isolation: cannot start the body: {error}"));
    let body_pid = body.id() as libc::pid_t;
    // The body is reaped here with every orphan, not through `Child`.
    std::mem::forget(body);
    loop {
        let mut status = 0;
        // SAFETY: waitpid(2) for any child of this process.
        let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
        if pid == body_pid {
            assert!(
                libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
                "isolation: the test body failed (wait status {status:#x})"
            );
            return;
        }
        if pid < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            panic!(
                "isolation: lost the test body: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

/// The Linux host: `/bin/sh` trees, `/proc/<pid>/stat` start times, and
/// `ns_last_pid` for PID reuse (which needs the PID namespace of
/// [`Isolation::DelegatedScopeAndPidNamespace`]).
#[derive(Debug, Clone)]
pub struct LinuxHost {
    sh: PathBuf,
    setsid: PathBuf,
    sleep: PathBuf,
}

const WAIT_FOR_RELEASE: &str = r#"while [ ! -e "$AH_CONTRACT_RELEASE" ]; do sleep 0.05; done"#;

impl LinuxHost {
    /// Find the programs the trees use.
    ///
    /// # Errors
    ///
    /// The name of a program that is not on `PATH`.
    pub fn new() -> Result<Self, String> {
        let find =
            |name: &str| find_program(name).ok_or_else(|| format!("`{name}` is not on PATH"));
        Ok(Self {
            sh: find("sh")?,
            setsid: find("setsid")?,
            sleep: find("sleep")?,
        })
    }

    fn script(&self, report: &Path, release: Option<&Path>, root: &str) -> Command {
        let mut command = Command::new(&self.sh);
        command.arg("-c").arg(root);
        command.env("AH_CONTRACT_REPORT", report);
        if let Some(release) = release {
            command.env("AH_CONTRACT_RELEASE", release);
        }
        command.env("AH_CONTRACT_SETSID", &self.setsid);
        command
            .env(
                "AH_CONTRACT_GRANDCHILD",
                r#"echo "grandchild $$" >> "$AH_CONTRACT_REPORT"; exec sleep 3600"#,
            )
            .env(
                "AH_CONTRACT_CHILD",
                r#"echo "child $$" >> "$AH_CONTRACT_REPORT"; sh -c "$AH_CONTRACT_GRANDCHILD" & exec sleep 3600"#,
            )
            .env(
                "AH_CONTRACT_DETACHED",
                r#"echo "detached $$" >> "$AH_CONTRACT_REPORT"; exec sleep 3600"#,
            )
            .env(
                "AH_CONTRACT_MEMBER",
                format!(r#"echo "member $$" >> "$AH_CONTRACT_REPORT"; {WAIT_FOR_RELEASE}; exit 0"#),
            )
            .env(
                "AH_CONTRACT_ESCAPER",
                r#"echo "escaper $$" >> "$AH_CONTRACT_REPORT"; exec sleep 3600"#,
            );
        command.stdin(Stdio::null());
        command
    }
}

/// The state letter and start time (`proc(5)` fields 3 and 22) of `pid`.
fn stat(pid: u32) -> Option<(String, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, tail) = text.rsplit_once(')')?;
    let mut fields = tail.split_whitespace();
    let state = fields.next()?.to_string();
    Some((state, fields.nth(18)?.parse().ok()?))
}

/// The start time of `pid`, zombies included.
fn start_time(pid: u32) -> Option<u64> {
    stat(pid).map(|(_, start)| start)
}

impl ContractHost for LinuxHost {
    fn tree(&self, report: &Path, release: &Path) -> Command {
        // The detached member is a background child of the root that calls
        // setsid(2) in place (it is not a group leader, so setsid(1) does not
        // fork): it leaves the root's group and session and stays its child.
        self.script(
            report,
            Some(release),
            &format!(
                r#"echo "root $$" >> "$AH_CONTRACT_REPORT"
sh -c "$AH_CONTRACT_CHILD" &
"$AH_CONTRACT_SETSID" sh -c "$AH_CONTRACT_DETACHED" &
{WAIT_FOR_RELEASE}
exit 0"#
            ),
        )
    }

    fn reuse_tree(&self, report: &Path, release: &Path) -> Command {
        self.script(
            report,
            Some(release),
            r#"echo "root $$" >> "$AH_CONTRACT_REPORT"
sh -c "$AH_CONTRACT_MEMBER" &
wait $!
echo reaped >> "$AH_CONTRACT_REPORT"
exec sleep 3600"#,
        )
    }

    fn escaping_tree(&self, report: &Path) -> Command {
        // setsid -f forks, the child starts a new session, and the parent
        // exits at once: the escaper is reparented before anything observes it.
        self.script(
            report,
            None,
            r#"echo "root $$" >> "$AH_CONTRACT_REPORT"
"$AH_CONTRACT_SETSID" -f sh -c "$AH_CONTRACT_ESCAPER" < /dev/null > /dev/null 2>&1
exec sleep 3600"#,
        )
    }

    fn spawn_unrelated(&self) -> std::io::Result<Child> {
        Command::new(&self.sleep).arg("3600").stdin(Stdio::null()).spawn()
    }

    fn identity(&self, pid: u32) -> Option<u64> {
        start_time(pid)
    }

    fn running(&self, pid: u32) -> Option<u64> {
        stat(pid)
            .filter(|(state, _)| state != "Z" && state != "X")
            .map(|(_, start)| start)
    }

    fn spawn_unrelated_with_pid(&self, pid: u32) -> Result<Child, String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            fs::write("/proc/sys/kernel/ns_last_pid", format!("{}", pid - 1)).map_err(|error| {
                format!(
                    "cannot write /proc/sys/kernel/ns_last_pid ({error}); the case needs \
                     Isolation::DelegatedScopeAndPidNamespace"
                )
            })?;
            let child = self.spawn_unrelated().map_err(|error| error.to_string())?;
            if child.id() == pid {
                return Ok(child);
            }
            let mut stray = child;
            let _ = stray.kill();
            let _ = stray.wait();
            if Instant::now() >= deadline {
                return Err(format!("another process kept taking pid {pid}"));
            }
        }
    }
}
