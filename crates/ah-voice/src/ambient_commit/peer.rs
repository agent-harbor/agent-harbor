// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `/proc` shows about the process at the other end of a D-Bus
//! connection: whether a sandbox confines it.
//!
//! A Confirm activation that the desktop relays over D-Bus (a notification
//! server's action, a tray host's menu item) confirms ambient input only when
//! its sender is unsandboxed: under the gate's threat model, sandboxed
//! processes are untrusted and unsandboxed processes of the same user are
//! trusted (see the [gate's documentation](crate::ambient_commit#threat-model)).
//! [`PeerProcess::inspect`] finds the sandboxes that matter there, from what
//! each one leaves in `/proc/<pid>`:
//!
//! - Flatpak bind-mounts `/.flatpak-info` into each app's sandbox, including
//!   the sandbox of the `xdg-dbus-proxy` that carries the app's bus traffic,
//!   and starts each app in an `app-flatpak-*` systemd scope
//!   (<https://docs.flatpak.org/en/latest/flatpak-command-reference.html#flatpak-metadata>);
//! - snapd confines each snap with an AppArmor profile, and runs it in a
//!   cgroup, labelled and named `snap.<snap>.<app>`
//!   (<https://snapcraft.io/docs/snap-confinement>);
//! - any other AppArmor profile shows in the process's label
//!   (`/proc/<pid>/attr/apparmor/current`), which reads `unconfined`, or ends
//!   in `(unconfined)`, for a process that no profile confines;
//! - bubblewrap, agent-harbor's own sandboxes (`specs/Sandboxing`) and
//!   containers run their processes in other namespaces
//!   (`/proc/<pid>/ns`, see namespaces(7));
//! - a seccomp filter or `no_new_privs` shows in `/proc/<pid>/status`
//!   (`Seccomp`, `NoNewPrivs`, see proc_pid_status(5)).
//!
//! A peer that `/proc` does not show completely is [`PeerSandbox::Unknown`],
//! and unverified: it exited, its process id is not one, or `/proc` refused a
//! read. A process that runs with file capabilities is not dumpable, and its
//! namespaces and root cannot be read; a notification server that runs so
//! cannot relay a confirm.

use std::fs;
use std::io;
use std::path::Path;

/// The namespaces that an unsandboxed peer shares with this process.
/// Agent-harbor's sandboxes use all four (`specs/Sandboxing`
/// § Isolation requirements); bubblewrap uses the user, mount and PID ones.
const SHARED_NAMESPACES: [&str; 4] = ["user", "mnt", "pid", "net"];

/// The process at the other end of a D-Bus connection, as `/proc` showed it
/// when [`PeerProcess::inspect`] looked: what
/// [`OnDeviceConfirmSurface::attest_peer_activation`](super::OnDeviceConfirmSurface::attest_peer_activation)
/// takes.
///
/// Only [`PeerProcess::inspect`] makes one, so a peer's sandbox always comes
/// from `/proc`, never from the caller:
///
/// ```compile_fail,E0451
/// use ah_voice::ambient_commit::{PeerProcess, PeerSandbox};
/// let forged = PeerProcess { pid: 4242, sandbox: PeerSandbox::None };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerProcess {
    pid: u32,
    sandbox: PeerSandbox,
}

/// What confines a peer process, as `/proc` shows it. Only
/// [`None`](Self::None) lets the peer relay a confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerSandbox {
    /// No sandbox: the process shares this process's user, mount, PID and
    /// network namespaces, carries no Flatpak or snap marker, no AppArmor
    /// profile confines it, and neither a seccomp filter nor `no_new_privs`
    /// restricts it.
    None,
    /// A Flatpak app, or the `xdg-dbus-proxy` that carries its bus traffic:
    /// `/.flatpak-info` in its root, or an `app-flatpak-*` cgroup.
    Flatpak,
    /// A snap: an AppArmor label or a cgroup named `snap.*`.
    Snap,
    /// Another AppArmor profile confines it.
    AppArmor,
    /// It runs in another user, mount, PID or network namespace than this
    /// process: bubblewrap, an agent-harbor sandbox, a container.
    Namespaced,
    /// A seccomp filter or `no_new_privs` restricts it.
    Restricted,
    /// `/proc` did not show it completely: the process exited, its process id
    /// is not one, `/proc` refused a read, or this platform has no `/proc`.
    Unknown,
}

impl PeerProcess {
    /// Inspect process `pid` through `/proc`.
    ///
    /// Pass the process id that the bus daemon reports for the sender of the
    /// activation: `ProcessID` from `GetConnectionCredentials`, or
    /// `GetConnectionUnixProcessID`, for the unique name in the message's
    /// sender field, which the bus daemon sets and the sender cannot choose
    /// (<https://dbus.freedesktop.org/doc/dbus-specification.html#bus-messages-get-connection-credentials>).
    /// The launcher must run in the desktop session's own namespaces: a peer
    /// is compared with this process.
    ///
    /// A process id can be reused once its process exits. Where the bus also
    /// returns `ProcessFD`, hold that pidfd while inspecting, and check after
    /// the inspection that its process is still alive; then the id was not
    /// reused in between.
    ///
    /// Outside Linux it reads nothing, and every peer is
    /// [`PeerSandbox::Unknown`]: there is no `/proc` there that shows a peer's
    /// sandbox. (`cfg!` keeps the reader compiled, and linted, everywhere.)
    pub fn inspect(pid: u32) -> Self {
        if cfg!(target_os = "linux") {
            Self::inspect_in(Path::new("/proc"), pid)
        } else {
            Self {
                pid,
                sandbox: PeerSandbox::Unknown,
            }
        }
    }

    /// Inspect process `pid` in the `/proc` tree at `proc_root`, comparing it
    /// with the tree's `self`. Tests pass a fake tree.
    pub(crate) fn inspect_in(proc_root: &Path, pid: u32) -> Self {
        let sandbox = classify(&proc_root.join(pid.to_string()), &proc_root.join("self"))
            .unwrap_or(PeerSandbox::Unknown);
        Self { pid, sandbox }
    }

    /// The process id that was inspected.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// What confines the process, as `/proc` showed it.
    pub fn sandbox(&self) -> PeerSandbox {
        self.sandbox
    }
}

/// The sandbox of the process whose `/proc` directory is `peer`, compared with
/// this process's (`this`). Any read that fails is an error, which the caller
/// turns into [`PeerSandbox::Unknown`]: what cannot be read is not verified.
fn classify(peer: &Path, this: &Path) -> io::Result<PeerSandbox> {
    // Read first, and parse last: a pid with no status is no live process.
    let status = fs::read_to_string(peer.join("status"))?;

    if has_flatpak_info(peer)? {
        return Ok(PeerSandbox::Flatpak);
    }
    if let Some(sandbox) = cgroup_sandbox(&fs::read_to_string(peer.join("cgroup"))?) {
        return Ok(sandbox);
    }
    if let Some(sandbox) = apparmor_sandbox(peer)? {
        return Ok(sandbox);
    }
    for namespace in SHARED_NAMESPACES {
        let theirs = fs::read_link(peer.join("ns").join(namespace))?;
        let ours = fs::read_link(this.join("ns").join(namespace))?;
        if theirs != ours {
            return Ok(PeerSandbox::Namespaced);
        }
    }
    if kernel_restricted(&status)? {
        return Ok(PeerSandbox::Restricted);
    }
    Ok(PeerSandbox::None)
}

/// Whether `/.flatpak-info` exists in the peer's root. Only its absence is a
/// "no": a root that cannot be read is an error, not an empty root.
fn has_flatpak_info(peer: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(peer.join("root").join(".flatpak-info")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// A Flatpak or snap unit in any of the peer's cgroup paths
/// (`hierarchy:controllers:path`, see cgroups(7)).
fn cgroup_sandbox(cgroup: &str) -> Option<PeerSandbox> {
    cgroup
        .lines()
        .filter_map(|line| line.splitn(3, ':').nth(2))
        .flat_map(|path| path.split('/'))
        .find_map(|unit| {
            if unit.starts_with("app-flatpak-") {
                Some(PeerSandbox::Flatpak)
            } else if unit.starts_with("snap.") {
                Some(PeerSandbox::Snap)
            } else {
                None
            }
        })
}

/// The sandbox that the peer's AppArmor label names, if any.
///
/// A kernel without the AppArmor interface has no `attr/apparmor` directory,
/// and one where AppArmor is not the active security module refuses the read
/// with `EINVAL`: no AppArmor profile confines anything there. Every other
/// label but `unconfined` is a profile that confines the process.
fn apparmor_sandbox(peer: &Path) -> io::Result<Option<PeerSandbox>> {
    let label = match fs::read_to_string(peer.join("attr").join("apparmor").join("current")) {
        Ok(label) => label,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let label = label.trim_end_matches(['\n', '\0']).trim();
    Ok(
        if label == "unconfined" || label.ends_with(" (unconfined)") {
            None
        } else if label.starts_with("snap.") {
            Some(PeerSandbox::Snap)
        } else {
            Some(PeerSandbox::AppArmor)
        },
    )
}

/// Whether `no_new_privs` or a seccomp mode is set in a `/proc/<pid>/status`.
/// A status without either field cannot say, and is an error.
fn kernel_restricted(status: &str) -> io::Result<bool> {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("no {name} field in status"),
                )
            })
    };
    let no_new_privs = field("NoNewPrivs:")?;
    let seccomp = field("Seccomp:")?;
    Ok(no_new_privs != "0" || seccomp != "0")
}

/// A fake `/proc` tree for tests: a `self` and peers, each with the files
/// that [`PeerProcess::inspect_in`] reads.
#[cfg(all(test, unix))]
pub(crate) mod fake_proc {
    use std::fs::{create_dir_all, remove_dir_all, write};
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// The namespace inode of the session's own namespaces, in the fake tree.
    pub(crate) const SESSION_NAMESPACE: u64 = 4_026_531_840;

    /// What one fake process shows. [`ProcEntry::unsandboxed`] is a process
    /// of the session with no sandbox; tests change one field from it.
    #[derive(Clone)]
    pub(crate) struct ProcEntry {
        pub(crate) status: Option<String>,
        pub(crate) cgroup: Option<String>,
        pub(crate) apparmor: Option<String>,
        pub(crate) flatpak_info: bool,
        /// Namespace inodes, in [`super::SHARED_NAMESPACES`] order; `None`
        /// leaves the link out.
        pub(crate) namespaces: [Option<u64>; 4],
    }

    impl ProcEntry {
        pub(crate) fn unsandboxed() -> Self {
            Self {
                status: Some(status(0, 0)),
                cgroup: Some("0::/user.slice/user-1000.slice/session-2.scope\n".to_string()),
                apparmor: Some("unconfined\n".to_string()),
                flatpak_info: false,
                namespaces: [Some(SESSION_NAMESPACE); 4],
            }
        }
    }

    /// A `/proc/<pid>/status` excerpt with the fields the inspection reads.
    pub(crate) fn status(no_new_privs: u8, seccomp: u8) -> String {
        format!(
            "Name:\tgnome-shell\nUid:\t1000\t1000\t1000\t1000\nNoNewPrivs:\t{no_new_privs}\nSeccomp:\t{seccomp}\nSeccomp_filters:\t0\n"
        )
    }

    pub(crate) struct FakeProc {
        root: PathBuf,
    }

    impl FakeProc {
        /// A fake tree whose `self` is a process of the session with no
        /// sandbox, under a directory unique to `test_name`.
        pub(crate) fn new(test_name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos();
            let root = std::env::temp_dir()
                .join("agent-harbor-test-fake-proc")
                .join(format!("{test_name}-{}-{nanos}", std::process::id()));
            create_dir_all(&root).expect("create the fake /proc");
            let fake = Self { root };
            fake.add("self", &ProcEntry::unsandboxed());
            fake
        }

        pub(crate) fn root(&self) -> &Path {
            &self.root
        }

        /// Add process `name` ("self" or a pid) as `entry` describes it.
        pub(crate) fn add(&self, name: &str, entry: &ProcEntry) {
            let dir = self.root.join(name);
            create_dir_all(dir.join("ns")).expect("create ns");
            create_dir_all(dir.join("root")).expect("create root");
            if let Some(status) = &entry.status {
                write(dir.join("status"), status).expect("write status");
            }
            if let Some(cgroup) = &entry.cgroup {
                write(dir.join("cgroup"), cgroup).expect("write cgroup");
            }
            if let Some(label) = &entry.apparmor {
                create_dir_all(dir.join("attr/apparmor")).expect("create attr/apparmor");
                write(dir.join("attr/apparmor/current"), label).expect("write label");
            }
            if entry.flatpak_info {
                write(
                    dir.join("root/.flatpak-info"),
                    "[Application]\nname=org.example.App\n",
                )
                .expect("write .flatpak-info");
            }
            for (namespace, inode) in super::SHARED_NAMESPACES.iter().zip(entry.namespaces) {
                if let Some(inode) = inode {
                    symlink(
                        format!("{namespace}:[{inode}]"),
                        dir.join("ns").join(namespace),
                    )
                    .expect("link namespace");
                }
            }
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            // Keep the tree of a failing test for its log to point at.
            if !std::thread::panicking() {
                let _ = remove_dir_all(&self.root);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::fake_proc::{FakeProc, ProcEntry, SESSION_NAMESPACE, status};
    use super::*;
    use crate::ambient_commit::tests::test_log;
    use std::io::Write;

    /// One fake peer, inspected; the log records what it showed.
    fn inspect_one(test_name: &str, case: &str, entry: &ProcEntry) -> PeerSandbox {
        let fake = FakeProc::new(&format!("{test_name}-{case}"));
        fake.add("4242", entry);
        PeerProcess::inspect_in(fake.root(), 4242).sandbox()
    }

    #[test]
    fn ambient_peer_without_a_sandbox_is_unsandboxed() {
        let name = "ambient_peer_without_a_sandbox_is_unsandboxed";
        let (path, mut log) = test_log(name);
        let unconfined_profile = ProcEntry {
            apparmor: Some("firefox (unconfined)\n".to_string()),
            ..ProcEntry::unsandboxed()
        };
        let no_apparmor = ProcEntry {
            apparmor: None,
            ..ProcEntry::unsandboxed()
        };
        for (case, entry) in [
            ("plain", ProcEntry::unsandboxed()),
            ("unconfined-profile", unconfined_profile),
            ("no-apparmor", no_apparmor),
        ] {
            let sandbox = inspect_one(name, case, &entry);
            writeln!(log, "{case}: {sandbox:?}").expect("write test log");
            assert_eq!(sandbox, PeerSandbox::None, "{case}; log={}", path.display());
        }
    }

    #[test]
    fn ambient_peer_sandboxes_are_found() {
        let name = "ambient_peer_sandboxes_are_found";
        let (path, mut log) = test_log(name);
        let base = ProcEntry::unsandboxed;
        let mut cases = vec![
            (
                "flatpak-info",
                ProcEntry {
                    flatpak_info: true,
                    ..base()
                },
                PeerSandbox::Flatpak,
            ),
            (
                "flatpak-cgroup",
                ProcEntry {
                    cgroup: Some(
                        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.example.App-12345.scope\n"
                            .to_string(),
                    ),
                    ..base()
                },
                PeerSandbox::Flatpak,
            ),
            (
                "snap-cgroup",
                ProcEntry {
                    cgroup: Some(
                        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.example.example-1a2b.scope\n"
                            .to_string(),
                    ),
                    ..base()
                },
                PeerSandbox::Snap,
            ),
            (
                "snap-label",
                ProcEntry {
                    apparmor: Some("snap.example.example (enforce)\n".to_string()),
                    ..base()
                },
                PeerSandbox::Snap,
            ),
            (
                "apparmor-profile",
                ProcEntry {
                    apparmor: Some("/usr/bin/example (enforce)\n".to_string()),
                    ..base()
                },
                PeerSandbox::AppArmor,
            ),
            (
                "no-new-privs",
                ProcEntry {
                    status: Some(status(1, 0)),
                    ..base()
                },
                PeerSandbox::Restricted,
            ),
            (
                "seccomp-filter",
                ProcEntry {
                    status: Some(status(0, 2)),
                    ..base()
                },
                PeerSandbox::Restricted,
            ),
        ];
        for (index, namespace) in SHARED_NAMESPACES.into_iter().enumerate() {
            let mut entry = base();
            entry.namespaces[index] = Some(SESSION_NAMESPACE + 1);
            cases.push((namespace, entry, PeerSandbox::Namespaced));
        }
        for (case, entry, want) in cases {
            let sandbox = inspect_one(name, case, &entry);
            writeln!(log, "{case}: {sandbox:?}, want {want:?}").expect("write test log");
            assert_eq!(sandbox, want, "{case}; log={}", path.display());
        }
    }

    #[test]
    fn ambient_peer_that_proc_cannot_show_is_unknown() {
        let name = "ambient_peer_that_proc_cannot_show_is_unknown";
        let (path, mut log) = test_log(name);
        let base = ProcEntry::unsandboxed;
        let mut cases = vec![
            (
                "no-status",
                ProcEntry {
                    status: None,
                    ..base()
                },
            ),
            (
                "status-without-seccomp",
                ProcEntry {
                    status: Some("Name:\tdaemon\nNoNewPrivs:\t0\n".to_string()),
                    ..base()
                },
            ),
            (
                "no-cgroup",
                ProcEntry {
                    cgroup: None,
                    ..base()
                },
            ),
        ];
        for (index, namespace) in SHARED_NAMESPACES.into_iter().enumerate() {
            let mut entry = base();
            entry.namespaces[index] = None;
            cases.push((namespace, entry));
        }
        for (case, entry) in cases {
            let sandbox = inspect_one(name, case, &entry);
            writeln!(log, "{case}: {sandbox:?}").expect("write test log");
            assert_eq!(
                sandbox,
                PeerSandbox::Unknown,
                "{case}; log={}",
                path.display()
            );
        }

        // A pid with no directory in the tree: an exited process.
        let fake = FakeProc::new(&format!("{name}-missing"));
        let missing = PeerProcess::inspect_in(fake.root(), 4242);
        writeln!(log, "missing: {missing:?}").expect("write test log");
        assert_eq!(missing.pid(), 4242, "log={}", path.display());
        assert_eq!(
            missing.sandbox(),
            PeerSandbox::Unknown,
            "log={}",
            path.display()
        );

        // The real `/proc`, for a process id above any pid_max.
        let real = PeerProcess::inspect(u32::MAX);
        writeln!(log, "real u32::MAX: {real:?}").expect("write test log");
        assert_eq!(
            real.sandbox(),
            PeerSandbox::Unknown,
            "log={}",
            path.display()
        );
    }
}
