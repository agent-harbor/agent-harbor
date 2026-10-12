// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-backstore lifecycle of the FUSE host
//! (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 7,
//! "Linux and macOS FUSE hosts").
//!
//! Runs the real `agentharborfs-fuse-host` binary against a real FUSE mount
//! (unprivileged, through `fusermount3`); no mocks. A host started without
//! `--backstore-root` must own a leased backstore of its own, a killed host's
//! backstore must be reclaimed by the next host's start, a cleanly unmounted
//! host must leave nothing behind, and a host handed a reclaimed lease must
//! refuse to start.

#![allow(clippy::disallowed_methods)]

#[cfg(target_os = "linux")]
mod linux_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const HOST_INFIX: &str = ".host-";

    fn host_binary() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"))
    }

    fn fuse_available() -> bool {
        Path::new("/dev/fuse").exists()
            && [
                "/run/wrappers/bin/fusermount3",
                "/usr/bin/fusermount3",
                "/bin/fusermount3",
            ]
            .iter()
            .any(|p| Path::new(p).exists())
    }

    fn fusermount() -> &'static str {
        [
            "/run/wrappers/bin/fusermount3",
            "/usr/bin/fusermount3",
            "/bin/fusermount3",
        ]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("fusermount3")
    }

    fn is_mounted(mount_point: &Path) -> bool {
        let Ok(mounts) = fs::read_to_string("/proc/self/mounts") else {
            return false;
        };
        let target = mount_point.to_string_lossy();
        mounts
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some(target.as_ref()))
    }

    fn host_sessions(base: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(base)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains(HOST_INFIX))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn session_dirs(base: &Path) -> Vec<String> {
        host_sessions(base).into_iter().filter(|n| !n.ends_with(".lease")).collect()
    }

    fn wait_until(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    struct Host {
        child: Option<Child>,
        mount_point: PathBuf,
        log: PathBuf,
    }

    impl Host {
        fn start(dirs: &Dirs, name: &str, extra: &[&std::ffi::OsStr]) -> Host {
            let mount_point = dirs.scratch.join(format!("mnt-{name}"));
            fs::create_dir_all(&mount_point).unwrap();
            let log = dirs.scratch.join(format!("{name}.log"));
            let log_file = fs::File::create(&log).unwrap();
            let child = Command::new(host_binary())
                .env("AH_AGENTHARBORFS_BACKSTORE_BASE", &dirs.base)
                .env("RUST_LOG", "info")
                .arg("--workspace-root")
                .arg(&dirs.workspace)
                .args(extra)
                .arg(&mount_point)
                .stdin(Stdio::null())
                .stdout(Stdio::from(log_file.try_clone().unwrap()))
                .stderr(Stdio::from(log_file))
                .spawn()
                .expect("spawn agentharborfs-fuse-host");
            Host {
                child: Some(child),
                mount_point,
                log,
            }
        }

        fn wait_mounted(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !is_mounted(&self.mount_point) {
                if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                    panic!(
                        "host exited ({status}) before mounting; log:\n{}",
                        fs::read_to_string(&self.log).unwrap_or_default()
                    );
                }
                assert!(
                    Instant::now() < deadline,
                    "host did not mount; log:\n{}",
                    fs::read_to_string(&self.log).unwrap_or_default()
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// SIGKILL: no unwinding, no `Drop`, like a crash or a harness timeout.
        fn kill(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = Command::new(fusermount()).args(["-u", "-z"]).arg(&self.mount_point).status();
        }

        /// A clean unmount: the FUSE session ends and the host exits normally.
        fn unmount(&mut self) -> std::process::ExitStatus {
            let status = Command::new(fusermount())
                .arg("-u")
                .arg(&self.mount_point)
                .status()
                .expect("run fusermount3 -u");
            assert!(status.success(), "fusermount3 -u failed");
            let mut child = self.child.take().unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    return status;
                }
                assert!(Instant::now() < deadline, "host did not exit after unmount");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            self.kill();
        }
    }

    struct Dirs {
        _root: tempfile::TempDir,
        base: PathBuf,
        workspace: PathBuf,
        scratch: PathBuf,
    }

    fn dirs() -> Dirs {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("backstores");
        let workspace = root.path().join("workspace");
        let scratch = root.path().join("scratch");
        for d in [&base, &workspace, &scratch] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(workspace.join("file.txt"), b"lower").unwrap();
        Dirs {
            base,
            workspace,
            scratch,
            _root: root,
        }
    }

    /// A host without `--backstore-root` leases a backstore of its own; a
    /// killed host's backstore survives the kill and is reclaimed by the next
    /// host's start; a cleanly unmounted host removes its own.
    #[test]
    fn fuse_host_leases_sweeps_and_removes_its_session_backstore() {
        if !fuse_available() {
            ci_skip_tracker::record_skipped_test(
                "session_backstore_lifecycle::fuse_host_leases_sweeps_and_removes_its_session_backstore",
                "/dev/fuse or fusermount3 is unavailable",
            );
            return;
        }
        let dirs = dirs();

        let mut first = Host::start(&dirs, "first", &[]);
        first.wait_mounted();
        let first_sessions = session_dirs(&dirs.base);
        assert_eq!(
            first_sessions.len(),
            1,
            "sessions: {:?}",
            host_sessions(&dirs.base)
        );
        assert!(
            dirs.base.join(format!("{}.lease", first_sessions[0])).is_file(),
            "lease missing: {:?}",
            host_sessions(&dirs.base)
        );
        // Writes go through the overlay to the session backstore.
        fs::write(first.mount_point.join("file.txt"), b"upper").unwrap();

        first.kill();
        assert_eq!(
            session_dirs(&dirs.base),
            first_sessions,
            "a killed host cannot clean up after itself"
        );

        // The kernel releases a dead process's locks asynchronously; the
        // next host's start-up sweep must reclaim the killed host's backstore.
        let mut second = Host::start(&dirs, "second", &[]);
        second.wait_mounted();
        wait_until(
            "the killed host's backstore to be reclaimed",
            Duration::from_secs(10),
            || !session_dirs(&dirs.base).contains(&first_sessions[0]),
        );
        let second_sessions = session_dirs(&dirs.base);
        assert_eq!(
            second_sessions.len(),
            1,
            "sessions: {:?}",
            host_sessions(&dirs.base)
        );
        assert_ne!(second_sessions, first_sessions);
        assert_eq!(
            fs::read(second.mount_point.join("file.txt")).unwrap(),
            b"lower",
            "a new host starts from the lower, not from a dead host's upper layer"
        );

        let status = second.unmount();
        assert!(status.success(), "host exited with {status}");
        assert!(
            host_sessions(&dirs.base).is_empty(),
            "a cleanly unmounted host left {:?}",
            host_sessions(&dirs.base)
        );
        assert_eq!(fs::read(dirs.workspace.join("file.txt")).unwrap(), b"lower");
    }

    /// A host attached to a supervisor's lease keeps the backstore alive after
    /// the supervisor lets go, and a host handed a reclaimed lease refuses to
    /// start.
    #[test]
    fn fuse_host_attaches_to_a_supervisor_lease_and_refuses_a_reclaimed_one() {
        if !fuse_available() {
            ci_skip_tracker::record_skipped_test(
                "session_backstore_lifecycle::fuse_host_attaches_to_a_supervisor_lease_and_refuses_a_reclaimed_one",
                "/dev/fuse or fusermount3 is unavailable",
            );
            return;
        }
        let dirs = dirs();
        let session = agentharborfs_core::session_backstore::SessionBackstore::create_in(
            &dirs.base,
            "supervised.host-",
        )
        .unwrap();
        let root = session.root().to_path_buf();
        let lease = session.lease_path().to_path_buf();

        let args = [
            std::ffi::OsStr::new("--backstore-root"),
            root.as_os_str(),
            std::ffi::OsStr::new("--backstore-lease"),
            lease.as_os_str(),
        ];
        let mut host = Host::start(&dirs, "attached", &args);
        host.wait_mounted();

        // The supervisor lets go while the host still uses the backstore.
        match session.close() {
            agentharborfs_core::session_backstore::TeardownOutcome::StillInUse => {}
            other => panic!("expected StillInUse while the host is attached, got {other:?}"),
        }
        assert!(root.is_dir(), "the backstore was removed under a live host");

        host.kill();
        wait_until(
            "the abandoned backstore to be swept",
            Duration::from_secs(10),
            || {
                agentharborfs_core::session_backstore::sweep_stale_sessions(&dirs.base);
                !root.exists()
            },
        );

        // The lease is gone now: a host handed it must not start.
        let mut refused = Host::start(&dirs, "refused", &args);
        let status = refused.child.take().unwrap().wait().unwrap();
        assert!(!status.success(), "a host started on a reclaimed lease");
        assert!(!is_mounted(&refused.mount_point));
        assert!(!root.exists(), "the refused host recreated the backstore");
    }
}
